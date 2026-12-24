#!/bin/bash
sudo apt-get update -qq && sudo apt-get install -y -qq dash busybox >/dev/null
. /etc/os-release; echo "$PRETTY_NAME"; tee --version | head -1; cat --version | head -1
export RCL_TEST_SHELLS=all
cargo test --locked -p rcl-rt --all-features --test kept --no-run 2>&1 | tail -1
bin=$(find target/debug -type f -perm -u+x -name 'kept-*' | head -1)
work() {
    mkdir -p "/tmp/w$1"; export TMPDIR=/tmp/w$1 RCL_LOG=/tmp/w$1/log
    runs=0 bad=0
    while [ $SECONDS -lt 1200 ] && [ $bad -lt 2 ]; do
        runs=$((runs + 1)); : >"$RCL_LOG"
        if ! "$bin" --exact a_program_that_waits_for_the_lost_connection_goes_on >"/tmp/w$1/out" 2>&1; then
            bad=$((bad + 1))
            { echo "=== worker $1 run $runs"; grep -A3 panicked "/tmp/w$1/out" | cut -c1-300; echo "--- log"; cut -c1-300 "$RCL_LOG" | head -60; } >>"/tmp/w$1/report"
        fi
    done
    echo "=== worker $1: $runs runs, $bad failed" >>"/tmp/w$1/report"
}
for i in $(seq 1 "$1"); do work "$i" & done; wait
cat /tmp/w*/report
