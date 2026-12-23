# look: the first part of write. Follows the links at the end of rcl_p and
# prints the path that it reaches and a NUL. Then the line of rcl_stat of
# that entry, or "dir" or "nodir" if nothing is there and its directory
# exists or not. For a regular file that has the size rcl_size, the line
# "content" and the content follow. Such a file is opened in every case:
# whether the runtime can read it must not depend on the content.
rcl_n=0
while [ -L "$rcl_p" ]; do
	rcl_n=$((rcl_n + 1))
	[ $rcl_n -le 40 ] || rcl_fail 5204 'passes through more than 40 symbolic links'
	rcl_t=$(readlink -n "$rcl_p" && printf .) || rcl_fail 5204 'is a link that cannot be read'
	rcl_t=${rcl_t%?}
	case $rcl_t in
	/*) rcl_p=$rcl_t ;;
	*)
		rcl_parent "$rcl_p"
		rcl_p=$rcl_d/$rcl_t
		;;
	esac
done
printf '%s\0' "$rcl_p"
if [ ! -e "$rcl_p" ]; then
	rcl_parent "$rcl_p"
	if [ -d "$rcl_d" ] && rcl_enter "$rcl_d"; then printf 'dir\n'; exit 0; fi
	rcl_gone "$rcl_p"
	[ -z "$rcl_y" ] || rcl_absent "$rcl_p"
	printf 'nodir\n'
	exit 0
fi
rcl_l=$(rcl_stat "$rcl_p") || rcl_fail 5204 'cannot be examined'
printf '%s\n' "$rcl_l"
[ -f "$rcl_p" ] || exit 0
{ true <"$rcl_p"; } 2>/dev/null || rcl_fail 5202 'cannot be read'
rcl_info "$rcl_p" || rcl_fail 5204 'cannot be examined'
if [ "$rcl_z" = "$rcl_size" ]; then
	printf 'content\n'
	cat "$rcl_p" || rcl_fail 5204 'could not be read to its end'
fi
