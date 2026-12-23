# write: replaces the regular file rcl_p, or creates it, with the rest of the
# input, rcl_size bytes, through a new file next to it. With rcl_new, the
# script receive.sh made that file already, and the input is empty. rcl_old is 1 if a
# file is replaced. The steps: the new file, which only the user of the
# session can read; its content; the owner and group rcl_own, if any; the
# mode rcl_mode; the SELinux label of the old file; the command of validate
# in "$@", if rcl_val is 1; a flush; the copy of the old file to rcl_bk, if
# set, with the owner and group rcl_bkown, if any, and the mode rcl_bkmode;
# mv. Nothing after mv fails: the label of a new path and the flush of the
# directory give warnings.
rcl_nt= rcl_bt=
rcl_clean() {
	[ -z "$rcl_nt" ] || rm -f "$rcl_nt"
	[ -z "$rcl_bt" ] || rm -f "$rcl_bt"
}
trap rcl_clean EXIT
trap 'exit 143' TERM HUP INT
if [ -e /sys/fs/selinux ]; then rcl_se=1; else rcl_se=; fi
rcl_parent "$rcl_p"
rcl_dd=$rcl_d
if [ -n "$rcl_new" ]; then
	rcl_nt=$rcl_new
else
	rcl_temp "$rcl_p" "$rcl_dd"
	rcl_nt=$rcl_t
	cat >"$rcl_nt" || rcl_fail 5204 'cannot get its content in a new file'
fi
rcl_info "$rcl_nt" || rcl_fail 5204 'cannot be examined'
[ "$rcl_z" = "$rcl_size" ] || rcl_fail 5204 'did not get its whole content: the input ended early'
if [ -n "$rcl_own" ]; then
	chown "$rcl_own" "$rcl_nt" || rcl_fail 5202 'cannot give its owner and group to a new file'
fi
chmod "$rcl_mode" "$rcl_nt" || rcl_fail 5202 'cannot give its mode to a new file'
if [ "$rcl_old" = 1 ] && [ -n "$rcl_se" ]; then
	chcon --reference="$rcl_p" "$rcl_nt" || rcl_fail 5204 'cannot give its SELinux label to a new file'
fi
if [ "$rcl_val" = 1 ]; then
	command -v "$1" >/dev/null 2>&1 || rcl_fail 5206 'cannot be validated: the command of validate cannot run'
	"$@" "$rcl_nt" </dev/null >/dev/null
	rcl_e=$?
	[ $rcl_e = 0 ] || rcl_fail 5206 "status $rcl_e"
fi
sync "$rcl_nt" || rcl_fail 5204 'cannot flush a new file'
if [ -n "$rcl_bk" ]; then
	rcl_bo=
	if [ -e "$rcl_bk" ] || [ -L "$rcl_bk" ]; then
		[ -f "$rcl_bk" ] && [ ! -L "$rcl_bk" ] ||
			rcl_fail 5203 "cannot be copied: the path of backup is $(rcl_kind "$rcl_bk"), not a regular file"
		rcl_bo=1
	fi
	rcl_parent "$rcl_bk"
	rcl_bd=$rcl_d
	[ -d "$rcl_bd" ] || rcl_fail 5201 'cannot be copied: the directory of backup does not exist'
	rcl_temp "$rcl_bk" "$rcl_bd"
	rcl_bt=$rcl_t
	cat "$rcl_p" >"$rcl_bt" || rcl_fail 5204 'cannot be copied to backup'
	rcl_info "$rcl_bt" || rcl_fail 5204 'cannot be copied to backup'
	[ "$rcl_z" = "$rcl_osize" ] || rcl_fail 5204 'changed while it was copied to backup'
	# The mode is for this owner and this group. A copy that cannot get them
	# stays for the user of the session alone.
	if [ -n "$rcl_bkown" ] && [ "$rcl_ug" != "$rcl_bkown" ]; then
		chown "$rcl_bkown" "$rcl_bt" 2>/dev/null || rcl_bkmode=0600
	fi
	chmod "$rcl_bkmode" "$rcl_bt" || rcl_fail 5202 'cannot be copied: the copy cannot get its mode'
	if [ -n "$rcl_bo" ] && [ -n "$rcl_se" ]; then
		chcon --reference="$rcl_bk" "$rcl_bt" || rcl_fail 5204 'cannot be copied: the copy cannot get the SELinux label of backup'
	fi
	sync "$rcl_bt" || rcl_fail 5204 'cannot be copied: the copy cannot be flushed'
	mv -f "$rcl_bt" "$rcl_bk" || rcl_fail 5204 'cannot be copied: the copy cannot replace backup'
	rcl_bt=
	if [ -z "$rcl_bo" ] && [ -n "$rcl_se" ]; then
		rcl_w=$(restorecon "$rcl_bk" 2>&1) || rcl_warn label-backup "$rcl_w"
	fi
	rcl_w=$(sync "$rcl_bd" 2>&1) || rcl_warn sync-backup "$rcl_w"
fi
mv -f "$rcl_nt" "$rcl_p" || rcl_fail 5204 'cannot be replaced by the new file'
rcl_nt=
if [ "$rcl_old" != 1 ] && [ -n "$rcl_se" ]; then
	rcl_w=$(restorecon "$rcl_p" 2>&1) || rcl_warn label "$rcl_w"
fi
rcl_w=$(sync "$rcl_dd" 2>&1) || rcl_warn sync "$rcl_w"
exit 0
