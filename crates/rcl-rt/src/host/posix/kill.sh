# kill: ends the process or the process group rcl_k ("-N" for a group):
# TERM, and KILL five seconds later. The runtime waits only for the start.
#
# macOS gives a signal to the members of a group one after the other. A shell
# whose child is dead could run its next command before its own signal comes.
# A stopped one cannot, so STOP goes ahead of KILL there. Not below sudo: a
# sudo around the group stops itself with it, and nobody wakes it.
kill -TERM $rcl_k 2>/dev/null
sleep 5
case $rcl_k in
-*) [ -n "$SUDO_UID" ] || [ "$(uname -s)" != Darwin ] || kill -STOP $rcl_k 2>/dev/null ;;
esac
kill -KILL $rcl_k 2>/dev/null
exit 0
