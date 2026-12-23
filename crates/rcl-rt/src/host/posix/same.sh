# same: whether the files rcl_new and rcl_p have the same bytes. Prints
# "same" or "differ", or "unknown" on a machine without cmp, which it need
# not have: the runtime then reads both files.
if ! command -v cmp >/dev/null 2>&1; then
	printf 'unknown\n'
	exit 0
fi
cmp -s "$rcl_new" "$rcl_p"
case $? in
0) printf 'same\n' ;;
1) printf 'differ\n' ;;
*) rcl_fail 5204 'cannot be compared with its new content' ;;
esac
