#!/bin/sh
# Names its terminal in "$0.tty", then obeys the words typed into it.
stty -echo
tty > "$0.tty"
escape=$(printf '\033')
draws=0
clicks=0

at() {
    printf '\033[%d;%dH%s' "$1" "$2" "$3"
}

while read -r word; do
    case $word in
    draw)
        # Marks the edges of the size the kernel reports.
        draws=$((draws + 1))
        size=$(stty size)
        rows=${size% *}
        cols=${size#* }
        printf '\033[2J'
        at 1 1 "SIZE ${cols}x$rows #$draws"
        at 2 $((cols - 4)) RIGHT
        at "$rows" 21 BOTTOM
        at "$rows" $((cols - 3)) EDGE
        printf '\033[H'
        ;;
    click)
        # READY follows the request for mouse reports, so whoever sees it can click.
        clicks=$((clicks + 1))
        saved=$(stty -g)
        stty -icanon min 1 time 0
        printf '\033[?1000h\033[?1006h'
        at 3 1 "READY $clicks"
        printf '\033[H'
        report=
        while :; do
            byte=$(dd bs=1 count=1 2>/dev/null)
            case $byte in
            '') exit ;;
            "$escape") ;;
            *) report=$report$byte ;;
            esac
            # The release ends the report.
            [ "$byte" = m ] && break
        done
        printf '\033[?1006l\033[?1000l'
        stty "$saved"
        at 4 1 "CLICK $clicks $report"
        printf '\033[H'
        ;;
    esac
done
