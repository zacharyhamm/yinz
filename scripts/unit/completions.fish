# Run in a fresh fish --no-config process. Complete against a fixture session
# to exercise the generated commands, the hand-written helper and their aliases.
$argv[1] setup --generate-completion fish | source
for status_code in $pipestatus
    test $status_code -eq 0; or exit 1
end

for shell in bash elvish fish zsh
    if not complete -C 'yinz setup --generate-completion ' | string match -qr "^$shell(\t|\$)"
        echo "Missing --generate-completion choice $shell" >&2
        exit 1
    end
end

function yinz
    if test "$argv[1]" = list-sessions
        contains -- --short $argv; or return 1
        contains -- --no-formatting $argv; or return 1
        echo fixture_session
    end
end

for command in attach a watch w terminal kill-session k delete-session d
    if not complete -C "yinz $command fixture_" | string match -qr '^fixture_session(\t|$)'
        echo "Missing session completion for $command" >&2
        exit 1
    end
end
