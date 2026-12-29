#!/bin/bash
# Slow-link control for the remote-pane fixture. Run as root in `remote`:
#
#   docker compose ... exec -T --user root remote link-profile hold
#
# The process owns the link for as long as its stdin is open. It prints `ready`
# once any leftover shaping is gone, then reads one request per line and
# answers each after it has taken effect:
#
#   shape <one-way delay ms> <loss %> <rate kbit/s> <queue packets> [jitter ms]
#   clean
#
# At end of input, or on HUP, INT or TERM, it removes all shaping and prints
# `restored`. The owner disappearing closes stdin, so nothing has to survive to
# clean up.
#
# Everything here is inside this container's network namespace. Ingress goes
# through a veth pair rather than an ifb device, because loading the ifb module
# can create devices in the host's namespace.
set -u

DEV=eth0
LOCK=/run/yinz-link-profile.lock

fail() {
    echo "link-profile: $*" >&2
    exit 1
}

shaping_left() {
    # Read into variables: `grep -q` closing a pipe early would look like a failure.
    local qdiscs links
    qdiscs=$(tc qdisc show dev "$DEV") || return 0
    links=$(ip -o link show) || return 0
    [[ $qdiscs =~ (prio|tbf|netem|ingress) || $links == *shape0* ]]
}

clear_link() {
    local qdiscs
    qdiscs=$(tc qdisc show dev "$DEV") || return 1
    if [[ $qdiscs == *"qdisc ingress"* ]]; then
        tc qdisc del dev "$DEV" ingress || return 1
    fi
    if [[ $qdiscs == *"qdisc prio"* ]]; then
        tc qdisc del dev "$DEV" root || return 1
    fi
    if ip link show shape0 >/dev/null 2>&1; then
        ip link del shape0 || return 1
    fi
    ! shaping_left
}

# tbf is the parent, so it splits segmentation-offload buffers into wire
# packets before netem sees them. netem alone would drop and delay a whole
# multi-segment buffer as if it were one packet. The burst admits one full frame.
#
# `replace` on an existing qdisc of the same kind changes it in place, so moving
# between two shapes never passes through a clean link.
shape() {
    local delay=$1 loss=$2 rate=$3 queue=$4 mtu
    shift 4
    local -a variation=()
    if [[ -n $jitter ]]; then
        variation=("${jitter}ms")
    fi
    mtu=$(cat "/sys/class/net/$DEV/mtu") || return 1
    tc qdisc replace "$@" handle 20: \
        tbf rate "${rate}kbit" burst $((mtu + 100)) limit 100000 || return 1
    tc qdisc replace "${@:1:2}" parent 20:1 handle 30: \
        netem delay "${delay}ms" "${variation[@]}" loss "${loss}%" limit "$queue"
}

# ARP belongs to the local segment, not to the slow link being imitated, so it
# bypasses the shaping. A long cut would otherwise make the neighbors forget this
# container's address, and they would hold packets sent during the cut and
# deliver them after it.
prepare_egress() {
    [[ $(tc qdisc show dev "$DEV") == *"qdisc prio"* ]] && return 0
    tc qdisc add dev "$DEV" root handle 1: \
        prio bands 2 priomap 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 || return 1
    tc filter add dev "$DEV" parent 1: protocol arp matchall classid 1:1
}

# Packets redirected into shape0 are delayed there and come out of shape1, which
# must carry eth0's address or the kernel discards them as someone else's.
prepare_ingress() {
    ip link show shape0 >/dev/null 2>&1 && return 0
    local mac
    mac=$(cat "/sys/class/net/$DEV/address") || return 1
    ip link add shape0 type veth peer name shape1 || return 1
    ip link set shape0 addrgenmode none || return 1
    ip link set shape1 addrgenmode none address "$mac" || return 1
    ip link set shape0 up || return 1
    ip link set shape1 up
}

# Only IPv4 is redirected: this network has no IPv6, and ARP is not shaped.
redirect_ingress() {
    [[ $(tc qdisc show dev "$DEV") == *"qdisc ingress"* ]] && return 0
    tc qdisc add dev "$DEV" handle ffff: ingress || return 1
    tc filter add dev "$DEV" parent ffff: protocol ip matchall \
        action mirred egress redirect dev shape0
}

restore() {
    local status=$?
    trap '' HUP INT TERM PIPE
    if clear_link; then
        echo restored
    else
        echo "link-profile: could not remove the shaping" >&2
        status=1
    fi
    exit "$status"
}

[[ $# -eq 1 && $1 == hold ]] || fail "usage: link-profile hold"
exec 9>"$LOCK" || fail "cannot open $LOCK"
flock -n 9 || fail "another process already holds the link profile"
trap restore EXIT
trap 'exit 1' HUP INT TERM
trap '' PIPE
clear_link || fail "could not remove leftover shaping"
echo ready

while read -r verb delay loss rate queue jitter; do
    case $verb in
    clean)
        clear_link || fail "could not clean the link"
        echo "applied clean"
        ;;
    shape)
        [[ -n $queue ]] || fail "incomplete shape: $delay $loss $rate"
        if ! { prepare_ingress &&
            prepare_egress &&
            shape "$delay" "$loss" "$rate" "$queue" dev shape0 root &&
            shape "$delay" "$loss" "$rate" "$queue" dev "$DEV" parent 1:2 &&
            redirect_ingress; }; then
            fail "could not shape the link; the kernel needs netem, tbf, prio, ingress, matchall and mirred"
        fi
        echo "applied shape $delay $loss $rate $queue${jitter:+ $jitter}"
        ;;
    *) fail "unknown request: $verb" ;;
    esac
done
