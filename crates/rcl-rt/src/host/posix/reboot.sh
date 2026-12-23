# reboot: starts the restart of the system of the machine rcl_p
# (operations.md, section 5.3). Neither program waits for the restart, and
# the connection can be lost before the script ends.
PATH=$PATH:/usr/sbin:/sbin
if command -v systemctl >/dev/null 2>&1; then
	rcl_w=$(systemctl reboot 2>&1) || rcl_fail 5006 "systemctl reboot failed on the machine $rcl_p: ${rcl_w%%"$rcl_nl"*}"
elif command -v shutdown >/dev/null 2>&1; then
	rcl_w=$(shutdown -r now 2>&1) || rcl_fail 5006 "shutdown -r now failed on the machine $rcl_p: ${rcl_w%%"$rcl_nl"*}"
else
	rcl_fail 5103 "the machine $rcl_p has neither systemctl nor shutdown"
fi
