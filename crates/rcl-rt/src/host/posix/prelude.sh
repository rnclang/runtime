# The functions of every script of host::posix. The bootstrap has set rcl_m
# to the mark of the call. A failure is one line on the standard error: the
# mark, "fail", the code, whether the script changed something (rcl_c), and a
# text that the runtime puts after the path of the call. The text can name
# paths and settings. What a tool said or a file holds can be a secret, so it
# is a third argument: its first line goes before the mark, where the runtime
# takes everything for a quote (secrets.md, section 7).
rcl_c=0
rcl_nl='
'
rcl_fail() {
	[ -z "$3" ] || printf '%s\n' "${3%%"$rcl_nl"*}" >&2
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
# rcl_label PATH KIND: gives PATH, which the script made, the SELinux label
# that the policy has for it. A problem there is a warning of KIND.
rcl_label() {
	[ -e /sys/fs/selinux ] || return 0
	rcl_w=$(restorecon "$1" 2>&1) || rcl_warn "$2" "$rcl_w"
}
# rcl_system: sets rcl_b to a text that is new at every start of the system,
# or to nothing. The first process tells the starts of a container apart,
# whose kernel goes on.
rcl_system() {
	rcl_b= rcl_i=
	if { IFS= read -r rcl_b </proc/sys/kernel/random/boot_id; } 2>/dev/null; then
		{ IFS= read -r rcl_i </proc/1/stat; } 2>/dev/null
		set -f
		set -- ${rcl_i##*\) }
		set +f
		if [ $# -lt 20 ]; then
			rcl_b=
			return
		fi
		shift 19
		rcl_b=$rcl_b.$1
	else
		rcl_b=$(PATH=$PATH:/usr/sbin:/sbin sysctl -n kern.bootsessionuuid 2>/dev/null)
	fi
}
# rcl_variant: sets rcl_v to g for the stat of GNU and BusyBox, and to b for
# that of BSD.
rcl_variant() {
	if [ -z "$rcl_v" ]; then
		if stat -c %s / >/dev/null 2>&1; then rcl_v=g; else rcl_v=b; fi
	fi
}
# rcl_stat PATH [-L]: one line about the entry at PATH: the variant of stat,
# the mode with the kind (hexadecimal for g, octal for b), the size, the time
# of the last change in seconds, and uid:gid:user:group. A link at its end is
# followed only with -L.
rcl_stat() {
	rcl_variant
	if [ "$rcl_v" = g ]; then
		stat $2 -c 'g %f %s %Y %u:%g:%U:%G' "$1"
	else
		stat $2 -f 'b %p %z %m %u:%g:%Su:%Sg' "$1"
	fi
}
# rcl_info PATH: sets rcl_z to the size of the file at PATH, through links,
# and rcl_ug to its uid:gid.
rcl_info() {
	set -- $(rcl_stat "$1" -L)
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
# rcl_gone PATH: why the shell finds nothing at PATH, through links at its
# end. Sets rcl_y to 5202 if a directory on the way may not be searched, to
# 5204 if the links do not end, and to nothing if nothing is there.
rcl_gone() {
	rcl_y= rcl_h=$1 rcl_n=0
	while :; do
		if [ -L "$rcl_h" ]; then
			rcl_n=$((rcl_n + 1))
			rcl_l=$(readlink -n "$rcl_h" && printf .)
			if [ $rcl_n -gt 40 ] || [ -z "$rcl_l" ]; then
				rcl_y=5204
				return
			fi
			rcl_l=${rcl_l%?}
			case $rcl_l in
			/*) rcl_h=$rcl_l ;;
			*)
				rcl_parent "$rcl_h"
				rcl_h=$rcl_d/$rcl_l
				;;
			esac
		elif [ -e "$rcl_h" ]; then
			if [ -d "$rcl_h" ] && ! rcl_enter "$rcl_h"; then rcl_y=5202; fi
			return
		else
			rcl_parent "$rcl_h"
			rcl_h=$rcl_d
		fi
	done
}
# rcl_absent PATH [TEXT]: fails because the shell finds nothing at PATH. TEXT
# goes before the reason.
rcl_absent() {
	rcl_gone "$1"
	case $rcl_y in
	5202) rcl_fail 5202 "$2cannot be reached: a directory on the way may not be searched" ;;
	5204) rcl_fail 5204 "$2passes through symbolic links that do not end" ;;
	*) rcl_fail 5201 "$2does not exist" ;;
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
# rcl_enter DIRECTORY: whether DIRECTORY may be searched. The test -x of
# BusyBox says no to root for a directory without any of these permissions.
rcl_enter() {
	[ -x "$1" ] || (CDPATH= cd "$1") >/dev/null 2>&1
}
# rcl_why DIRECTORY: the code of a failure to change an entry of DIRECTORY.
rcl_why() {
	if [ -w "$1" ] && rcl_enter "$1"; then printf 5204; else printf 5202; fi
}
# rcl_beside TARGET DIRECTORY: sets rcl_h to the path of a new entry in
# DIRECTORY, hidden and named after TARGET. A name that is too long for that
# is left out. Cut in the middle of a character it would not be text, and
# the tools of uutils and the file systems of macOS refuse such a name. The
# number keeps two entries of one call apart.
rcl_count=0
rcl_beside() {
	rcl_count=$((rcl_count + 1))
	rcl_h=${1##*/}
	[ "$(printf '%.200s' "$rcl_h")" = "$rcl_h" ] || rcl_h=
	rcl_h=$2/.$rcl_h.rcl.${rcl_m#rclmark-}.$rcl_count
}
# rcl_temp TARGET DIRECTORY: creates an empty file next to TARGET that only
# the user of the session can read, and sets rcl_t to its path. A script that
# ends removes rcl_t with rcl_drop, also if the signal comes while the file is
# created. The caller takes the path with "x=$rcl_t rcl_t=".
rcl_t=
rcl_drop() {
	[ -z "$rcl_t$rcl_nt$rcl_bt" ] || rm -f "$rcl_t" "$rcl_nt" "$rcl_bt"
}
rcl_temp() {
	rcl_beside "$1" "$2"
	rcl_t=$rcl_h
	(
		umask 077
		set -C
		: >"$rcl_t"
	) 2>/dev/null || rcl_fail "$(rcl_why "$2")" 'cannot create a new file in its directory'
}
# rcl_known: fails if the machine does not know the user rcl_user or the group
# rcl_group, of which each can be empty. An id is always known. The failure of
# chown does not say whether the name or the right was missing. find is not a
# tool that a machine must have: without it, or with a find that does not know
# the test, the failure of chown counts.
rcl_known() {
	rcl_lookup user "$rcl_user"
	rcl_lookup group "$rcl_group"
}
rcl_lookup() {
	case $2 in *[!0-9]*) ;; *) return 0 ;; esac
	command -v find >/dev/null 2>&1 || return 0
	if find / -prune "-$1" "$2" >/dev/null 2>&1; then return 0; fi
	if find / -prune "-$1" 0 >/dev/null 2>&1; then rcl_unknown "$1" "$2"; fi
}
rcl_unknown() {
	rcl_fail 5204 "cannot get its $1: the machine does not know the $1 $2"
}
# rcl_chown PATH: gives PATH the user rcl_user and the group rcl_group. An id
# gets a "+", because chown takes digits for a name first. The chown of
# BusyBox does not know the "+", and takes digits for an id.
rcl_chown() {
	rcl_i=
	case $rcl_user in '' | *[!0-9]*) ;; *) rcl_i=+ ;; esac
	case $rcl_group in '') rcl_j= ;; *[!0-9]*) rcl_j=: ;; *) rcl_j=:+ ;; esac
	case $rcl_i$rcl_j in
	*+*) chown "$rcl_i$rcl_user$rcl_j$rcl_group" "$1" 2>/dev/null && return ;;
	esac
	chown "$rcl_user${rcl_group:+:}$rcl_group" "$1"
}
# rcl_acl PATH: whether the file at PATH has an ACL. On Linux without getfacl, ls
# says it, but not the one of BusyBox.
rcl_acl() {
	rcl_variant
	if [ "$rcl_v" = b ]; then
		[ -n "$(ls -lde "$1" | rcl_entries)" ]
		return
	fi
	if command -v getfacl >/dev/null 2>&1; then
		[ -n "$(getfacl -cps "$1" 2>/dev/null)" ]
		return
	fi
	case $(ls -ld "$1" 2>/dev/null) in
	??????????+*) return 0 ;;
	esac
	return 1
}
# rcl_clear PATH: takes away the ACL that PATH has from its directory. A file
# system without ACLs can refuse that, so it is done only if there is one.
rcl_clear() {
	rcl_acl "$1" || return 0
	if [ "$rcl_v" = b ]; then chmod -N "$1"; else setfacl -b "$1"; fi
}
# rcl_entries: the entries of an ACL of macOS, from the output of ls -lde. A
# line of an entry is " 0: user:daemon allow read".
rcl_entries() {
	while IFS= read -r rcl_l; do
		case $rcl_l in ' '*[0-9]': '*) printf '%s\n' "${rcl_l#*: }" ;; esac
	done
}
# rcl_keep FROM TO: gives the new file TO the extended attributes and the ACL
# of FROM. The ACL of Linux gives no user a right until chmod sets its mask
# and the rights of the others, and a file on macOS has the same ACL at the
# end. It comes before chown, which takes the capabilities of a program away
# that cp can have copied. The cp of BusyBox copies no attributes.
rcl_keep() {
	rcl_variant
	if [ "$rcl_v" = b ]; then
		rcl_a=$(ls -lde "$1" | rcl_entries)
		if [ -n "$rcl_a" ]; then
			printf '%s\n' "$rcl_a" | chmod -E "$2"
		else
			rcl_clear "$2"
		fi
		return
	fi
	if cp --attributes-only --preserve=xattr "$1" "$2" 2>/dev/null; then
		# Without its file xattr.conf, cp can copy the ACL as an attribute.
		chmod 0600 "$2" || return
	fi
	rcl_acl "$1" || {
		rcl_clear "$2"
		return
	}
	rcl_a=$(getfacl -cpE "$1") || return
	printf '%s\n' "$rcl_a" | while IFS= read -r rcl_l; do
		case $rcl_l in
		mask::* | other::*) printf '%s::---\n' "${rcl_l%%:*}" ;;
		*) printf '%s\n' "$rcl_l" ;;
		esac
	done | setfacl --set-file=- "$2"
}
# rcl_blind MODE: whether the owner of a file with MODE, four digits, may not
# read it. sync has to open a file, so for such a mode it comes before chmod.
rcl_blind() {
	case $1 in *[4-7]??) return 1 ;; esac
}
# rcl_format: whether the file rcl_f starts with #! or like a binary of Linux
# or macOS. The system refuses another file, but the shell would take it for a
# script and run its lines. The system decides about a file that may not be
# read.
rcl_format() (
	[ -r "$rcl_f" ] || exit 0
	LC_ALL=C
	IFS= read -r rcl_l <"$rcl_f"
	case $rcl_l in '#!'* | ?ELF*) exit 0 ;; esac
	for rcl_b in '\317\372\355\376' '\316\372\355\376' '\312\376\272\276' '\312\376\272\277'; do
		case $rcl_l in "$(printf "$rcl_b")"*) exit 0 ;; esac
	done
	exit 1
)
# rcl_search PROGRAM: finds PROGRAM by the rules of operations.md, section
# 3.1. Sets rcl_f to its path, and rcl_x to what exec gets: PROGRAM itself
# where exec finds the same file by that name, so that the process gets it as
# its first argument, and the path otherwise. Without a program it fails and
# sets rcl_y to a code and rcl_w to a text.
rcl_nf='cannot be started: it has no line #! and is no binary of the system. Name its interpreter, as in ["sh", "script"]'
rcl_search() {
	rcl_f=$1
	case $1 in
	*/*)
		rcl_x=$1
		rcl_y=5102 rcl_w='does not exist'
		[ -e "$1" ] || [ -L "$1" ] || return 1
		rcl_y=5103 rcl_w='cannot be started: it is not a file that may be executed'
		[ -f "$1" ] && [ -x "$1" ] || return 1
		rcl_w=$rcl_nf
		rcl_format
		return
		;;
	esac
	rcl_f= rcl_s= rcl_y=5102 rcl_w='is not in PATH'
	set -f
	rcl_o=$IFS
	IFS=:
	for rcl_d in $PATH; do
		case $rcl_d in
		/*) if [ -f "$rcl_d/$1" ] && [ -x "$rcl_d/$1" ]; then
			rcl_f=$rcl_d/$1
			break
		fi ;;
		*) if [ -e "${rcl_d:-.}/$1" ]; then rcl_s=1; fi ;;
		esac
	done
	IFS=$rcl_o
	set +f
	[ -n "$rcl_f" ] || return 1
	rcl_y=5103 rcl_w=$rcl_nf
	rcl_format || return 1
	rcl_x=$rcl_f
	# exec does not skip an entry that is empty or relative, so it would take
	# a file of that name there. A shell of BusyBox that prefers its own tools
	# to those of PATH knows cat without any PATH.
	if [ -z "$rcl_s" ] && ! (PATH=/dev/null && command -v cat) >/dev/null 2>&1; then rcl_x=$1; fi
}
