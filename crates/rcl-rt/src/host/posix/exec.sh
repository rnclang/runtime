# exec: starts the program rcl_prog with the arguments "$@". rcl_dir, if set,
# is the working directory. rcl_path, if rcl_haspath is 1, is the PATH that
# the process gets. rcl_env holds the assignments of env as words of the
# shell. The program is searched in PATH by the rules of operations.md,
# section 3.1. It gets the name rcl_prog as its first argument where the
# shell would find the same file by that name, and its path otherwise. It
# replaces the shell, so the transport reports its own exit code or signal,
# and it reads the rest of the input, or the file rcl_in, if set. That path is
# relative to the directory in which the shell started.
if [ -n "$rcl_in" ]; then
	[ -e "$rcl_in" ] || rcl_fail 5201 "cannot get its input: $rcl_in does not exist"
	[ -f "$rcl_in" ] || rcl_fail 5203 "cannot get its input: $rcl_in is $(rcl_kind "$rcl_in"), not a regular file"
	{ true <"$rcl_in"; } 2>/dev/null || rcl_fail 5202 "cannot get its input: $rcl_in cannot be read"
	exec <"$rcl_in"
fi
if [ -n "$rcl_dir" ]; then
	[ -d "$rcl_dir" ] || rcl_fail 5103 'cannot be used as the working directory: it does not exist or is not a directory'
	cd "$rcl_dir" 2>/dev/null || rcl_fail 5103 'cannot be used as the working directory'
fi
[ "$rcl_haspath" = 1 ] && PATH=$rcl_path
case $rcl_prog in
*/*)
	[ -e "$rcl_prog" ] || [ -L "$rcl_prog" ] || rcl_fail 5102 'does not exist'
	[ -f "$rcl_prog" ] && [ -x "$rcl_prog" ] || rcl_fail 5103 'cannot be started: it is not a file that may be executed'
	rcl_x=$rcl_prog
	;;
*)
	rcl_x=
	set -f
	rcl_o=$IFS
	IFS=:
	for rcl_d in $PATH; do
		case $rcl_d in
		/*) if [ -f "$rcl_d/$rcl_prog" ] && [ -x "$rcl_d/$rcl_prog" ]; then
			rcl_x=$rcl_d/$rcl_prog
			break
		fi ;;
		esac
	done
	IFS=$rcl_o
	set +f
	[ -n "$rcl_x" ] || rcl_fail 5102 'is not in PATH'
	[ "$(command -v "$rcl_prog")" = "$rcl_x" ] && rcl_x=$rcl_prog
	;;
esac
rcl_go
eval "$rcl_env exec \"\$rcl_x\" \"\$@\""
