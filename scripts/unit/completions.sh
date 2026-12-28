# Run once in an unconfigured Bash and once in an unconfigured Zsh.
set -e
if [[ -n ${ZSH_VERSION:-} ]]; then
    shell=zsh
    autoload -Uz compinit
    compinit -D -i
else
    shell=bash
fi

generated=$("$1" setup --generate-completion "$shell")
source <(printf '%s\n' "$generated")

# A helper must use the user's command lookup, even in a different checkout.
# Show argument boundaries so a space in a path cannot go unnoticed.
yinz() {
    printf '<%s>' "$@"
}

expect_args() {
    local expected=$1 actual
    shift
    actual=$("$@")
    if [[ $actual != "$expected" ]]; then
        printf '%s in %s produced %s, expected %s\n' "$1" "$shell" "$actual" "$expected" >&2
        return 1
    fi
}

expect_args '<pipe>' yzpipe
expect_args '<pipe><-p><file:/a folder/plugin.kdl>' yzpipe 'file:/a folder/plugin.kdl'
expect_args '<edit><a file>' yze 'a file'
expect_args '<edit><--floating><a file>' yzef 'a file'
expect_args '<edit><--in-place><a file>' yzei 'a file'
expect_args "<run><--name><echo hello><--><$shell><-ic><echo hello>" yzr echo hello
expect_args "<run><--name><echo hello><--floating><--><$shell><-ic><echo hello>" yzrf echo hello
expect_args "<run><--name><echo hello><--in-place><--><$shell><-ic><echo hello>" yzri echo hello
