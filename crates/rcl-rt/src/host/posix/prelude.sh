# The functions of every script of host::posix. The bootstrap has set rcl_m
# to the mark of the call. A failure is one line on the standard error: the
# mark, "fail", the code, whether the script changed something (rcl_c), and a
# text that the runtime puts after the path of the call.
rcl_c=0
rcl_nl='
'
rcl_fail() {
	printf '%s fail %s %s %s\n' "$rcl_m" "$1" "$rcl_c" "$2" >&2
	exit 1
}
# rcl_go: what follows on both outputs is the output of the program.
rcl_go() {
	printf '%s go\n' "$rcl_m"
	printf '%s go\n' "$rcl_m" >&2
}
# rcl_warn KIND TEXT: a problem after the point of success.
rcl_warn() {
	printf '%s warn %s %s\n' "$rcl_m" "$1" "${2%%"$rcl_nl"*}"
}
# rcl_variant: sets rcl_v to g for the stat of GNU and BusyBox, and to b for
# that of BSD.
rcl_variant() {
	if [ -z "$rcl_v" ]; then
		if stat -c %s / >/dev/null 2>&1; then rcl_v=g; else rcl_v=b; fi
	fi
}
# rcl_stat PATH: one line about the entry at PATH, without following a link
# at its end: the variant of stat, the mode with the kind (hexadecimal for g,
# octal for b), the size, the time of the last change in seconds, and
# uid:gid:user:group.
rcl_stat() {
	rcl_variant
	if [ "$rcl_v" = g ]; then
		stat -c 'g %f %s %Y %u:%g:%U:%G' "$1"
	else
		stat -f 'b %p %z %m %u:%g:%Su:%Sg' "$1"
	fi
}
# rcl_info PATH: sets rcl_z to the size and rcl_ug to uid:gid.
rcl_info() {
	set -- $(rcl_stat "$1")
	[ $# -ge 5 ] || return 1
	rcl_z=$3
	rcl_ug=${5%:*:*}
}
# rcl_parent PATH: sets rcl_d to the directory of PATH, "." for a bare name.
rcl_parent() {
	case $1 in
	*/*/* | [!/]*/*) rcl_d=${1%/*} ;;
	/*) rcl_d=/ ;;
	*) rcl_d=. ;;
	esac
}
# rcl_kind PATH: the kind of the entry at PATH, in words.
rcl_kind() {
	if [ -L "$1" ]; then
		printf 'a symbolic link'
	elif [ -d "$1" ]; then
		printf 'a directory'
	elif [ -f "$1" ]; then
		printf 'a regular file'
	else
		printf 'neither a file nor a directory'
	fi
}
# rcl_why DIRECTORY: the code of a failure to change an entry of DIRECTORY.
rcl_why() {
	if [ -w "$1" ] && [ -x "$1" ]; then printf 5204; else printf 5202; fi
}
# rcl_temp TARGET DIRECTORY: creates an empty file next to TARGET that only
# the user of the session can read, and sets rcl_t to its path.
rcl_temp() {
	rcl_t=$2/.$(printf '%.200s' "${1##*/}").rcl.${rcl_m#rclmark-}
	(
		umask 077
		set -C
		: >"$rcl_t"
	) 2>/dev/null || rcl_fail "$(rcl_why "$2")" 'cannot create a new file in its directory'
}
