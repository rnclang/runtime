# system: prints a text that is new at every start of the system, or an
# empty line. After a loss, attach.sh prints it too: a directory that is not
# there says nothing about the program if the system started again.
rcl_system
printf '%s\n' "$rcl_b"
