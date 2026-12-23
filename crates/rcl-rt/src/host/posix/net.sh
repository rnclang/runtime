# net: what the machine says about its network (network.md, sections 3.1 and
# 3.2). One line NAME=VALUE for each variable of rcl_names that is set, with
# the first line of its value, if that is not empty. Then, after the mark "go",
# the certificate store: the file that SSL_CERT_FILE names, or the first of
# rcl_stores, whichever is there first. A machine without a store, or with
# one that the user cannot read, gives nothing.
for rcl_k in $rcl_names; do
	eval "rcl_x=\${$rcl_k-}"
	rcl_x=${rcl_x%%"$rcl_nl"*}
	[ -z "$rcl_x" ] || printf '%s=%s\n' "$rcl_k" "$rcl_x"
done
rcl_p=
for rcl_x in "${SSL_CERT_FILE-}" $rcl_stores; do
	[ -z "$rcl_p" ] && [ -n "$rcl_x" ] && [ -f "$rcl_x" ] && rcl_p=$rcl_x
done
rcl_go
[ -z "$rcl_p" ] || [ ! -r "$rcl_p" ] || cat <"$rcl_p"
