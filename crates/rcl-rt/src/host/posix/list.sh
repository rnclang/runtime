# list: for each entry of the directory rcl_p, its name and a NUL, then the
# line of rcl_stat, or "gone" for an entry that went away. The pattern .*
# also finds a name whose second byte is no character, which [!.] does not. A
# case would take such a name for ".": the C library of Alpine ends the text
# at that byte.
if [ ! -d "$rcl_p" ]; then
	[ -e "$rcl_p" ] && rcl_fail 5203 "is $(rcl_kind "$rcl_p"), not a directory"
	rcl_absent "$rcl_p"
fi
[ -r "$rcl_p" ] && rcl_enter "$rcl_p" || rcl_fail 5202 'cannot be listed'
for rcl_f in "$rcl_p"/* "$rcl_p"/.*; do
	rcl_l=${rcl_f##*/}
	if [ "$rcl_l" = . ] || [ "$rcl_l" = .. ]; then continue; fi
	if [ -e "$rcl_f" ] || [ -L "$rcl_f" ]; then
		printf '%s\0' "${rcl_f##*/}"
		rcl_stat "$rcl_f" 2>/dev/null || printf 'gone\n'
	fi
done
