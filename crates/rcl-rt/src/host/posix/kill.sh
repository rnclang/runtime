# kill: ends the process or the process group rcl_k ("-N" for a group):
# TERM, and KILL five seconds later. The runtime waits only for the start.
kill -TERM $rcl_k 2>/dev/null
sleep 5
kill -KILL $rcl_k 2>/dev/null
exit 0
