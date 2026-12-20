list=$HOME/listing
case "$*" in
  *--print0*) end='\000'; tr '\000' '\n' < /dev/stdin > "$list" ;;
  *) end='\n'; cat > "$list" ;;
esac
printf 'FZF_READY\r\n' > /dev/tty
IFS= read -r wanted < /dev/tty
[ -n "$wanted" ] || exit 130
path=$(grep -F -- "$wanted" "$list") || exit 2
printf "%s$end" "$path"
