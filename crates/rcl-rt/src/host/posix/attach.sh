# attach: picks up the program of a call whose connection was lost, with the
# functions of keep.sh. rcl_o1 and rcl_o2 are the numbers of bytes that the
# runtime has of its two outputs. Before "go" it prints the state:
#
#   absent SYSTEM   the program did not start, and now it cannot start
#   nowhere         the directory is not there and cannot be made
#   strange         the directory is not the one of the call
#   held PID STATE  STATE is "runs" or "ended"
rcl_state() {
	printf '%s state %s\n' "$rcl_m" "$*"
}
rcl_me=$$
rcl_system
if mkdir -m 700 "$rcl_keep" 2>/dev/null; then
	# The directory stays for a while: the first call can still be on its way.
	# The file is for a later call, if the answer of this one is lost too.
	{ : >"$rcl_keep/none"; } 2>/dev/null
	(rcl_me= && rcl_leave) </dev/null >/dev/null 2>&1 &
	rcl_state absent "$rcl_b"
	exit 0
fi
if [ ! -d "$rcl_keep" ]; then
	rcl_state nowhere
	exit 0
fi
# The first call can be about to fill the directory.
rcl_n=0 rcl_a= rcl_p= rcl_w=
until { { IFS= read -r rcl_a && IFS= read -r rcl_p && IFS= read -r rcl_w; } <"$rcl_keep/who"; } 2>/dev/null; do
	if [ -e "$rcl_keep/none" ]; then
		rcl_state absent "$rcl_b"
		exit 0
	fi
	rcl_n=$((rcl_n + 1))
	[ $rcl_n -le 10 ] || break
	sleep 1
done
if [ "$rcl_a" != "$rcl_token" ] || [ -z "$rcl_w" ]; then
	rcl_state strange
	exit 0
fi
rcl_who "$rcl_me"
{ printf '%s\n%s\n' "$rcl_me" "$rcl_t" >"$rcl_keep/held"; } 2>/dev/null
# A cat of the first call that waits for the old connection holds the program
# up as soon as the pipes are full.
for rcl_i in 1 2; do
	rcl_n= rcl_h=
	{ { IFS= read -r rcl_n && IFS= read -r rcl_h; } <"$rcl_keep/cat$rcl_i"; } 2>/dev/null
	[ -n "$rcl_h" ] || continue
	rcl_who "$rcl_n"
	[ "$rcl_t" != "$rcl_h" ] || kill -KILL "$rcl_n" 2>/dev/null
done
# rcl_over: whether nothing more comes: sets rcl_n to 1 if the program ended,
# and to 2 if it is gone.
rcl_over() {
	rcl_n=
	if [ -e "$rcl_keep/end" ]; then
		rcl_n=1
	else
		rcl_who "$rcl_p"
		if [ "$rcl_t" != "$rcl_w" ]; then rcl_n=2; fi
	fi
	[ -n "$rcl_n" ]
}
rcl_nap() {
	sleep 0.2 2>/dev/null || sleep 1
}
if rcl_over; then rcl_state held "$rcl_p" ended; else rcl_state held "$rcl_p" runs; fi
rcl_go
# The runtime can have bytes that tee has not written to the file yet.
for rcl_i in 1 2; do
	if [ $rcl_i = 1 ]; then rcl_h=$rcl_o1; else rcl_h=$rcl_o2; fi
	until [ $(wc -c <"$rcl_keep/$rcl_i") -ge "$rcl_h" ] || rcl_over; do rcl_nap; done
done
# rcl_skip N: reads N bytes of its input, so that the next reader of the same
# descriptor goes on behind them. tail does not move the descriptor on every
# system: the one of Ubuntu 26.04 leaves it at the start.
rcl_skip() {
	[ "$1" -lt 65536 ] || dd bs=65536 count=$(($1 / 65536)) of=/dev/null
	[ $(($1 % 65536)) = 0 ] || dd bs=$(($1 % 65536)) count=1 of=/dev/null
} 2>/dev/null
exec 3<"$rcl_keep/1" 4<"$rcl_keep/2"
rcl_skip "$rcl_o1" <&3
rcl_skip "$rcl_o2" <&4
while :; do
	rcl_over
	rcl_i=$rcl_n
	cat <&3
	cat <&4 >&2
	[ -z "$rcl_i" ] || break
	rcl_mine || exit 0
	rcl_nap
done
exec 3<&- 4<&-
rcl_e=
if [ "$rcl_i" = 2 ]; then
	rcl_e=gone
elif [ -e "$rcl_keep/whole" ]; then
	{ IFS= read -r rcl_e <"$rcl_keep/end"; } 2>/dev/null || rcl_nap
	[ -n "$rcl_e" ] || { IFS= read -r rcl_e <"$rcl_keep/end"; } 2>/dev/null
fi
rcl_end ${rcl_e:-short}
