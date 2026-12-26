# keep: the functions of a call whose program outlives its connection
# (sessions.md, section 5.4). rcl_keep is the directory of the call, which
# both outputs go to on their way to the runtime, and rcl_token a word that
# only the runtime knows. rcl_secs says how long a directory stays that
# nobody fetches. attach.sh picks the program up after a loss. rcl_call counts
# the calls for this directory: 0 for the one that starts the program.
rcl_sys=$PATH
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
# rcl_first: makes the directory, and takes it for this call. Only one call
# can do that: the shell makes the file only if it is not there. mkdir does
# not tell: the one of Ubuntu 26.04 also succeeds if another call makes the
# directory at the same moment.
rcl_first() {
	mkdir -m 700 "$rcl_keep" 2>/dev/null
	(set -C && : >"$rcl_keep/first") 2>/dev/null
}
# rcl_mine: whether this call has to remove the directory: it is there, and
# no later call that still runs has it. Each call has a file of its own, so an
# older one that was held up takes nothing from a later one.
rcl_mine() {
	[ -d "$rcl_keep" ] || return 1
	for rcl_h in "$rcl_keep"/held*; do
		[ "${rcl_h##*/held}" -gt "$rcl_call" ] 2>/dev/null || continue
		rcl_j= rcl_v=
		{ { IFS= read -r rcl_j && IFS= read -r rcl_v; } <"$rcl_h"; } 2>/dev/null
		[ -n "$rcl_v" ] || continue
		rcl_who "$rcl_j"
		[ "$rcl_t" != "$rcl_v" ] || return 1
	done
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
# rcl_tee FILE: tee with room for two more descriptors: one for the file, and
# one too few for a pipe. The tee of Ubuntu 26.04 copies through two pipes of
# its own, and ends in the middle if the second one is smaller than the first.
# That happens when the user has as many pipes as the system allows. Without
# them it reads and writes as every other tee. The two that are left are above
# 9, where a shell needs them if tee is a script.
rcl_tee() (
	exec 3<&0 4<&0 5<&0 6<&0 7<&0 8<&0 9<&0
	ulimit -n 12
	exec tee "$1"
)
# rcl_copy N: copies its input to the file N and to its output. An output
# that nobody takes any longer, or a full disk, does not disturb the program.
# The signals that end the program do not end its copies: it can still print
# something. attach.sh ends a cat whose reader is gone and that waits for it.
rcl_copy() {
	trap '' HUP INT TERM
	{ rcl_tee "$rcl_keep/$1" || rm -f "$rcl_keep/whole"; } | {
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
	for rcl_i in cat dd mkdir mv rm sleep tee wc; do
		command -v $rcl_i >/dev/null 2>&1 || rcl_unkept
	done
	# bash leaves a subshell without its trap when the program cannot start.
	# So it looks before. What else can go wrong then is an exit code.
	[ -z "$BASH_VERSION" ] || rcl_interpreter
	rcl_system
	rcl_who $$
	[ -n "$rcl_t" ] || rcl_unkept
	if ! rcl_first; then
		# A later call was faster and told the runtime that nothing started.
		[ ! -e "$rcl_keep/first" ] || exit 1
		rm -rf "$rcl_keep"
		rcl_unkept
	fi
	{
		: >"$rcl_keep/1" && : >"$rcl_keep/2" && : >"$rcl_keep/whole" && : >"$rcl_keep/last" &&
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
	# A program can send a signal to its own group, as kill 0 in a script does.
	# This shell is in the group too, and has to tell how the program ended.
	trap '' HUP INT TERM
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
						trap - HUP INT TERM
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
	# The file has its new name only with its content. It exists from the start,
	# so that a full disk cannot hide the end of the program.
	(printf '%s %s\n' $rcl_k "$rcl_i" >"$rcl_keep/last") 2>/dev/null || rm -f "$rcl_keep/whole"
	mv -f "$rcl_keep/last" "$rcl_keep/end" 2>/dev/null
	rcl_end $rcl_k "$rcl_i"
}
# rcl_end HOW...: tells behind both outputs how the program ended.
rcl_end() {
	trap '' PIPE
	printf '%s end %s\n' "$rcl_m" "$*" 2>/dev/null
	printf '%s end %s\n' "$rcl_m" "$*" >&2 2>/dev/null
	rcl_leave
}
