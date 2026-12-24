# keep: the functions of a call whose program outlives its connection
# (sessions.md, section 5.4). rcl_keep is the directory of the call, which
# both outputs go to on their way to the runtime, and rcl_token a word that
# only the runtime knows. rcl_secs says how long a directory stays that
# nobody fetches. attach.sh picks the program up after a loss.
rcl_me= rcl_sys=$PATH
# rcl_unkept: this machine cannot keep the program. Nothing started: the
# runtime makes the call again without a directory.
rcl_unkept() {
	printf '%s unkept\n' "$rcl_m"
	exit 0
}
# rcl_who PID: sets rcl_t to a text that tells the process PID from every
# other one that had or gets this number: when it started, and in which
# start of the system. Without such a process rcl_t is empty.
rcl_who() {
	rcl_t=
	if { IFS= read -r rcl_t <"/proc/$1/stat"; } 2>/dev/null; then
		set -f
		set -- ${rcl_t##*\) }
		set +f
		shift 19
		rcl_t=$1
	elif [ ! -e /proc/self/stat ]; then
		set -f
		set -- $(LC_ALL=C TZ=UTC0 ps -o lstart= -p "$1" 2>/dev/null)
		set +f
		rcl_t=$*
	fi
	[ -z "$rcl_t" ] || rcl_t="$rcl_t $rcl_b"
}
# rcl_mine: whether this call has to remove the directory: it is there, and
# no later call that still runs took it over.
rcl_mine() {
	[ -d "$rcl_keep" ] || return 1
	rcl_h= rcl_j=
	{ { IFS= read -r rcl_h && IFS= read -r rcl_j; } <"$rcl_keep/held"; } 2>/dev/null
	[ -n "$rcl_j" ] && [ "$rcl_h" != "$rcl_me" ] || return 0
	rcl_who "$rcl_h"
	[ "$rcl_t" != "$rcl_j" ]
}
# rcl_leave: waits until the runtime says that it has everything. If its
# connection ends instead, the directory stays for a while.
rcl_leave() {
	cd /
	exec >/dev/null 2>&1
	rcl_a=
	IFS= read -r rcl_a
	while [ "$rcl_a" != ok ] && [ "$rcl_secs" -gt 0 ]; do
		sleep 5
		rcl_secs=$((rcl_secs - 5))
		rcl_mine || exit 0
	done
	rm -rf "$rcl_keep"
	exit 0
}
# rcl_copy N: copies its input to the file N and to its output. An output
# that nobody takes any longer, or a full disk, does not disturb the program.
# The signals that end the program do not end its copies: it can still print
# something. attach.sh ends a cat whose reader is gone and that waits for it.
rcl_copy() {
	trap '' HUP INT TERM
	{ tee "$rcl_keep/$1" || rm -f "$rcl_keep/whole"; } | {
		exec 7<&0
		cat <&7 &
		rcl_i=$!
		rcl_who $rcl_i
		printf '%s\n%s\n' $rcl_i "$rcl_t" >"$rcl_keep/cat$1"
		wait $rcl_i || cat <&7 >/dev/null
	}
}
# rcl_kept [ARGUMENT...]: runs the program as rcl_run does, and tells how it
# ended behind both outputs.
rcl_kept() {
	PATH=$rcl_sys
	[ "$rcl_g" = 1 ] || rcl_unkept
	for rcl_i in cat dd rm sleep tee wc; do
		command -v $rcl_i >/dev/null 2>&1 || rcl_unkept
	done
	# bash leaves a subshell without its trap when the program cannot start.
	# So it looks before. What else can go wrong then is an exit code.
	[ -z "$BASH_VERSION" ] || rcl_interpreter
	rcl_system
	rcl_who $$
	[ -n "$rcl_t" ] || rcl_unkept
	if ! mkdir -m 700 "$rcl_keep" 2>/dev/null; then
		# A later call was faster and told the runtime that nothing started.
		[ ! -e "$rcl_keep" ] && [ ! -L "$rcl_keep" ] || exit 1
		rcl_unkept
	fi
	{
		: >"$rcl_keep/1" && : >"$rcl_keep/2" && : >"$rcl_keep/whole" &&
			printf '%s\n%s\n%s\n' "$rcl_token" $$ "$rcl_t" >"$rcl_keep/who"
	} 2>/dev/null || {
		rm -rf "$rcl_keep"
		rcl_unkept
	}
	# The connection can be gone already. The program starts all the same.
	# The old bash that is the sh of macOS keeps a text that it could not
	# write, and gives it to the next file: hence the subshell.
	trap '' PIPE
	(rcl_go)
	trap - PIPE
	exec 5>&1 6>&2
	# What the shell says about the end of the program, and the exit code:
	# a file could not take them from a full disk.
	rcl_e=$(
		{
			{
				{
					# From 5.1 on, bash does not say that a signal ended the program
					# when it runs under the name sh, in its POSIX mode.
					[ -z "$BASH_VERSION" ] || set +o posix
					(
						[ "$rcl_haspath" != 1 ] || PATH=$rcl_path
						rcl_run "$@"
					) </dev/null 2>&3 3>&- 4>&- 5>&- 6>&-
					printf 'x%s' $? >&4
				} 2>&4 | (rcl_copy 1) >&5 2>/dev/null 3>&-
			} 3>&1 | (rcl_copy 2) >&6 2>/dev/null
		} 4>&1
	)
	exec 5>&- 6>&-
	rcl_i=${rcl_e##*x}
	case $rcl_i in '' | *[!0-9]*) exit 1 ;; esac
	rcl_k=code
	if [ "$rcl_i" -gt 256 ]; then
		rcl_k=signal rcl_i=$((rcl_i - 256))
	elif [ "$rcl_i" -gt 128 ] && [ -n "${rcl_e%x*}" ]; then
		rcl_k=signal rcl_i=$((rcl_i - 128))
	fi
	{ printf '%s %s\n' $rcl_k "$rcl_i" >"$rcl_keep/end"; } 2>/dev/null || rm -f "$rcl_keep/whole"
	rcl_end $rcl_k "$rcl_i"
}
# rcl_end HOW...: tells behind both outputs how the program ended.
rcl_end() {
	trap '' PIPE
	printf '%s end %s\n' "$rcl_m" "$*" 2>/dev/null
	printf '%s end %s\n' "$rcl_m" "$*" >&2 2>/dev/null
	rcl_leave
}
