# kernel: prints the name of the kernel of the machine, as uname -s gives
# it (sessions.md, section 4.2). A machine without uname, a uname that
# fails and an empty name are RCL5307.
command -v uname >/dev/null 2>&1 || rcl_fail 5307 'it has no uname'
rcl_k=$(uname -s) || rcl_fail 5307 'uname -s failed'
[ -n "$rcl_k" ] || rcl_fail 5307 'uname -s printed nothing'
printf '%s\n' "$rcl_k"
