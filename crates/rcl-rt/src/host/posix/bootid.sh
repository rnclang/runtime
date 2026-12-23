# bootid: prints a value that the system of the machine rcl_p makes new at
# every start (operations.md, section 5.3): the boot id of Linux, or the
# second in which macOS started. sysctl prints that time as
# "{ sec = N, usec = N } date", and the part below the second can move when
# the clock is corrected.
rcl_i=/proc/sys/kernel/random/boot_id
if [ -r "$rcl_i" ]; then
	rcl_b=$(cat "$rcl_i") || rcl_fail 5006 "cannot read $rcl_i of the machine $rcl_p"
else
	PATH=$PATH:/usr/sbin:/sbin
	command -v sysctl >/dev/null 2>&1 || rcl_fail 5006 "the machine $rcl_p has no boot id: it has neither $rcl_i nor sysctl"
	rcl_b=$(sysctl -n kern.boottime) || rcl_fail 5006 "the machine $rcl_p has no boot id: sysctl does not know kern.boottime"
	rcl_b=${rcl_b#*sec = }
	rcl_b=${rcl_b%%,*}
fi
[ -n "$rcl_b" ] || rcl_fail 5006 "the boot id of the machine $rcl_p is empty"
printf '%s\n' "$rcl_b"
