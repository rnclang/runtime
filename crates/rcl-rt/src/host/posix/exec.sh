# exec: starts the program rcl_prog with the arguments "$@". rcl_dir, if set,
# is the working directory. rcl_path, if rcl_haspath is 1, is the PATH that
# the process gets. rcl_env holds the assignments of env as words of the
# shell. The program replaces the shell, so the transport reports its own
# exit code or signal, and it reads the rest of the input, or the file
# rcl_in, if set. That path is relative to the directory in which the shell
# started. With rcl_keep, the functions of keep.sh stand before this script,
# and the program runs below the shell.
if [ -n "$rcl_in" ]; then
	[ -e "$rcl_in" ] || rcl_absent "$rcl_in" "cannot get its input: $rcl_in "
	[ -f "$rcl_in" ] || rcl_fail 5203 "cannot get its input: $rcl_in is $(rcl_kind "$rcl_in"), not a regular file"
	{ true <"$rcl_in"; } 2>/dev/null || rcl_fail 5202 "cannot get its input: $rcl_in cannot be read"
	exec <"$rcl_in"
fi
if [ -n "$rcl_dir" ]; then
	[ -d "$rcl_dir" ] || rcl_fail 5103 'cannot be used as the working directory: it does not exist or is not a directory'
	cd "$rcl_dir" 2>/dev/null || rcl_fail 5103 'cannot be used as the working directory'
fi
[ "$rcl_haspath" = 1 ] && PATH=$rcl_path
rcl_search "$rcl_prog" || rcl_fail "$rcl_y" "$rcl_w"
# rcl_interpreter: fails if the program is a script whose interpreter cannot
# run. A shell calls the script a missing file then.
rcl_interpreter() {
	{ IFS= read -r rcl_l <"$rcl_f"; } 2>/dev/null
	case $rcl_l in
	'#!'*)
		set -f
		set -- ${rcl_l#??}
		set +f
		[ -f "$1" ] && [ -x "$1" ] || rcl_fail 5103 'cannot be started: its interpreter is not a file that may be executed' "interpreter $1"
		;;
	esac
}
# rcl_unstarted: tells that the program did not take the place of the shell,
# after what the shell itself said about that. The entries of env can hold
# IFS.
rcl_unstarted() {
	unset IFS
	rcl_interpreter
	rcl_fail 5103 'cannot be started'
}
# rcl_run [ARGUMENT...]: puts the program in the place of the shell. A shell
# that cannot start the program ends, and its trap runs. A program that starts
# takes no trap with it. The old bash that is the sh of macOS loses the trap,
# so bash goes on after exec instead.
rcl_run() {
	trap rcl_unstarted EXIT
	[ -z "$BASH_VERSION" ] || shopt -s execfail 2>/dev/null
	eval "$rcl_env exec \"\$rcl_x\" \"\$@\""
	trap - EXIT
	rcl_unstarted
}
[ -z "$rcl_keep" ] || rcl_kept "$@"
rcl_go
rcl_run "$@"
