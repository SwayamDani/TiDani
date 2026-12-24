#!/bin/bash
# The 12-node test on Azure with the Rust node (node/crates/aligner) in place of the Python
# aligner, on the accounts, workspaces and node registrations of the last Python run (tag
# az11011425): nothing is signed up, provisioned or registered again, except test E's temporary
# node, which reuses the earlier temporary node's owner. Starts the
# VMs, sends the Rust binary and model, copies run/ down from fleet-a and out to the others,
# indexes (each node embeds its own corpus), starts the nodes, waits for the laptop's LLM,
# runs the same tests, collects
# the results, and always deallocates. Log: $LAB_ROOT/azure-rust.log.
#
# Record only: the VMs (resource group swarm-test) and the accounts it reuses are deleted, so it
# does not run as is.
#
# Settings (environment):
#   RUST_NODE_BIN    the Linux `aligner` binary to run on the VMs (Ubuntu 24.04: glibc <= 2.39).
#                    Default: $REPO/node/target/release/aligner, which only runs if it was
#                    built for that glibc: the script checks on fleet-a before anything else.
#   RUST_NODE_MODEL  the embedding model directory (has manifest.json).
#                    Default: $REPO/node/target/embed-model
#   REPO             the checkout whose e2e/multinode is sent. Default: this script's checkout.
#   LAB_ROOT         working directory for logs and known_hosts (default ~/swarm-router-lab)
#   OUT_ROOT         where each run's results go (default ~/swarm-fleet-results-rust)
#   FLEET_TAG        the accounts' tag; must be the run whose run/ is on fleet-a. Default az11011425
#   NO_SIGNUPS       1 (default): no new staging account; test D's remove-member is NOT RUN (it
#                    deletes the account it uses). 0: it runs, signing up one throwaway member.
#   INDEX_PARALLEL   nodes indexing at once per VM (default 1; each may use all 4 vCPUs)
#   RUST_CPUS        the per-node CPU pinning while serving (default: the Python run's)
#   REINDEX          1 (default): delete each node's Rust index first, so every node indexes afresh
#                    with this binary. 0: keep them (only if built by the same index format).
#   LLM_WAIT_MIN     minutes to wait for the testing server after indexing (default 120)
#   TESTS            default "B:30 C:0:60:0 D D3:lifestyle-a E:nowait F:2,4,8" (the Python run's)
export PATH=$HOME/.local/bin:$PATH
L=${LAB_ROOT:-$HOME/swarm-router-lab}; mkdir -p "$L"
REPO=${REPO:-$(cd "$(dirname "$0")/../.." && pwd)}
RUST_NODE_BIN=${RUST_NODE_BIN:-$REPO/node/target/release/aligner}
RUST_NODE_MODEL=${RUST_NODE_MODEL:-$REPO/node/target/embed-model}
FTAG=${FLEET_TAG:-az11011425}
NO_SIGNUPS=${NO_SIGNUPS:-1}
INDEX_PARALLEL=${INDEX_PARALLEL:-1}
RUST_CPUS=${RUST_CPUS-0,1,2,3,0,1,2,3,0,1,2,3,0,1}
TESTS=${TESTS:-B:30 C:0:60:0 D D3:lifestyle-a E:nowait F:2,4,8}
LLM_WAIT_MIN=${LLM_WAIT_MIN:-120}
REINDEX=${REINDEX:-1}
STAGE=rs$(date +%m%d%H%M); LIMIT_S=28800
OUT=${OUT_ROOT:-$HOME/swarm-fleet-results-rust}/$STAGE
# The Python run's root: run/ and the corpora are there, and the classifications name its paths.
ROOT=/home/swarm/swarm-fleet-az
RG=swarm-test
declare -A IP
declare -A NODES=(
  [fleet-a]="lifestyle-a science-a technology-a writing-a"
  [fleet-b]="lifestyle-b science-b technology-b writing-b"
  [fleet-c]="recreation-a recreation-b extra-a extra-b bravo-a bravo-b")
ALL="${NODES[fleet-a]} ${NODES[fleet-b]} ${NODES[fleet-c]}"
VMS=(fleet-a fleet-b fleet-c)
KNOWN=$L/az-rust-known_hosts
SSH="ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=30 -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=$KNOWN"
LLM=https://llm-staging.example.com/health
# Matches the nodes' command line, not this pattern's own (the brackets).
NODE_PATTERN='rust/aligne[r] serve'
mkdir -p "$OUT"; exec > >(tee -a "$L/azure-rust.log") 2>&1
say() { echo "=== $(date '+%H:%M:%S') $*"; }

# The VMs have no public address while kept: each run attaches a temporary one and deletes it.
attach_ips() {
  for v in "${VMS[@]}"; do
    nic=$(az vm show -g $RG -n "$v" --query "networkProfile.networkInterfaces[0].id" -o tsv) || return 1
    cfg=$(az network nic show --ids "$nic" --query "ipConfigurations[0].name" -o tsv) || return 1
    pub=$(az network nic show --ids "$nic" --query "ipConfigurations[0].publicIPAddress.id" -o tsv)
    if [ -z "$pub" ]; then
      # In the VM's own region: the three VMs are in different regions from the group.
      loc=$(az vm show -g $RG -n "$v" --query location -o tsv) || return 1
      az network public-ip create -g $RG -n "$v-tmpip" -l "$loc" --sku Standard --allocation-method Static --only-show-errors -o none || return 1
      az network nic ip-config update -g $RG --nic-name "${nic##*/}" -n "$cfg" --public-ip-address "$v-tmpip" --only-show-errors -o none || return 1
      pub=$(az network public-ip show -g $RG -n "$v-tmpip" --query id -o tsv)
    fi
    IP[$v]=$(az network public-ip show --ids "$pub" --query ipAddress -o tsv)
    say "$v at ${IP[$v]}"
  done
}
release_ips() {
  for v in "${VMS[@]}"; do
    az network public-ip show -g $RG -n "$v-tmpip" -o none 2>/dev/null || continue
    nic=$(az vm show -g $RG -n "$v" --query "networkProfile.networkInterfaces[0].id" -o tsv)
    cfg=$(az network nic show --ids "$nic" --query "ipConfigurations[0].name" -o tsv)
    az network nic ip-config update -g $RG --nic-name "${nic##*/}" -n "$cfg" --remove publicIPAddress --only-show-errors -o none
    az network public-ip delete -g $RG -n "$v-tmpip" --only-show-errors -o none && say "released $v's address"
  done
}
deallocate() {
  for _ in 1 2 3 4 5; do
    # Only the fleet's VMs: the resource group also holds meas-a, which a measurement session may be using.
    for v in "${VMS[@]}"; do az vm deallocate -g $RG -n "$v" --only-show-errors -o none --no-wait; done
    for v in "${VMS[@]}"; do az vm wait -g $RG -n "$v" --custom "instanceView.statuses[?code=='PowerState/deallocated']" --timeout 600 -o none 2>/dev/null; done
    S=$(for v in "${VMS[@]}"; do az vm get-instance-view -g $RG -n "$v" --query "instanceView.statuses[?starts_with(code,'PowerState')].displayStatus" -o tsv; done | sort -u)
    say "power state: $S"
    [ "$S" = "VM deallocated" ] && return 0
    sleep 30
  done
  say "DEALLOCATE FAILED: stop the VMs by hand"
}
credits() {
  for v in "${VMS[@]}"; do
    id=$(az vm show -g $RG -n "$v" --query id -o tsv)
    c=$(az monitor metrics list --resource "$id" --metric "CPU Credits Remaining" --interval PT5M --query "value[0].timeseries[0].data[-2].average" -o tsv 2>/dev/null)
    echo "$v: ${c:-?} CPU credits"
  done
}
collect() {
  for v in "${VMS[@]}"; do
    mkdir -p "$OUT/$v"
    rsync -a -e "$SSH" --exclude nodes --exclude run --exclude rust swarm@"${IP[$v]}":$ROOT/ "$OUT/$v/" 2>/dev/null
    rsync -a -e "$SSH" swarm@"${IP[$v]}":'az-*.log' "$OUT/$v/" 2>/dev/null
  done
}
finish() {
  trap - EXIT INT TERM
  if [ -n "${STARTED:-}" ]; then
    say "stopping nodes"
    for v in "${VMS[@]}"; do [ -n "${IP[$v]:-}" ] && $SSH swarm@"${IP[$v]}" "pkill -TERM -f '$NODE_PATTERN'; sleep 8; pkill -9 -f '$NODE_PATTERN'" 2>/dev/null; done
    say "collecting results"; collect
  fi
  rm -rf "$L/az-rust-run"
  # The timer subshell and its sleep: a sleep left behind outlives the run (and holds its parent's files).
  [ -n "${WATCH:-}" ] && { pkill -P "$WATCH" 2>/dev/null; kill "$WATCH" 2>/dev/null; }
  [ -n "${STARTED:-}" ] && deallocate
  release_ips
  say "finished; results in $OUT"
  exit
}
trap finish EXIT INT TERM
pids=()
( sleep $LIMIT_S; say "time limit reached"; kill -TERM $$ ) & WATCH=$!

# on <vm> <step> <seconds> <command>: survives a dropped connection; fails on a failed command.
on() {
  local v=$1 s=$2 t=$3 c=$4 ip=${IP[$1]} end=$((SECONDS + $3))
  $SSH swarm@"$ip" "rm -f az-$s.done; setsid nohup bash -c '. ~/fleet-az-rust.env 2>/dev/null; $c; echo \$? > ~/az-$s.done' > az-$s.log 2>&1 < /dev/null &"
  while [ $SECONDS -lt $end ]; do
    r=$($SSH swarm@"$ip" "cat az-$s.done 2>/dev/null")
    if [ -n "$r" ]; then [ "$r" = 0 ] && return 0; say "$v $s exited $r"; $SSH swarm@"$ip" "tail -5 az-$s.log" | cut -c1-160; return 1; fi
    sleep 15
  done
  say "$v $s ran past $t s"; return 1
}

[ -x "$RUST_NODE_BIN" ] || { say "no binary at RUST_NODE_BIN=$RUST_NODE_BIN"; exit 1; }
[ -f "$RUST_NODE_MODEL/manifest.json" ] || { say "no model at RUST_NODE_MODEL=$RUST_NODE_MODEL"; exit 1; }
NEED=$(objdump -T "$RUST_NODE_BIN" 2>/dev/null | grep -o 'GLIBC_2\.[0-9]*' | sort -uV | tail -1)
say "binary $RUST_NODE_BIN (needs ${NEED:-?}; the VMs have GLIBC_2.39), model $RUST_NODE_MODEL, code from $REPO"
az account show -o none || { say "not logged in to Azure"; exit 1; }
say "stage $STAGE on tag $FTAG: indexing first; the testing server is needed only for the tests"

say "starting VMs"
STARTED=1
# shellcheck disable=SC2046 # one id per word
for v in "${VMS[@]}"; do az vm start -g $RG -n "$v" --only-show-errors -o none --no-wait || exit 1; done
for v in "${VMS[@]}"; do az vm wait -g $RG -n "$v" --custom "instanceView.statuses[?code=='PowerState/running']" --timeout 900 -o none || exit 1; done
attach_ips || { say "could not give the VMs addresses"; exit 1; }
rm -f "$KNOWN"
for v in "${VMS[@]}"; do
  for i in $(seq 1 40); do $SSH swarm@"${IP[$v]}" true 2>/dev/null && break; [ "$i" = 40 ] && { say "$v unreachable"; exit 1; }; sleep 10; done
  say "$v up: $($SSH swarm@"${IP[$v]}" "free -m | awk 'NR==2{print \$7\" MB free\"}'; df -h --output=avail / | tail -1; test -f $ROOT/run/state.json && echo has-run")"
done
credits

say "sending the Rust node, code and data"
for v in "${VMS[@]}"; do (
  ip=${IP[$v]}
  cd "$REPO" && rsync -aR -e "$SSH" --delete --exclude __pycache__ e2e/multinode swarm@"$ip":swarm/ || exit 1
  # Each node appends to logs/<name>.log: the earlier runs' logs move aside, so these are this stage's.
  $SSH swarm@"$ip" "mkdir -p $ROOT/rust/model $ROOT/logs/before-$STAGE $ROOT/run $ROOT/nodes $ROOT/data; mv $ROOT/logs/*.log $ROOT/logs/before-$STAGE/ 2>/dev/null; true" || exit 1
  rsync -azL -e "$SSH" "$RUST_NODE_BIN" swarm@"$ip":$ROOT/rust/aligner || exit 1
  rsync -azL -e "$SSH" --delete "$RUST_NODE_MODEL/" swarm@"$ip":$ROOT/rust/model/ || exit 1
  rsync -a -e "$SSH" "$L/fleet/data/answer-key.json" "$L/fleet/data/split.json" swarm@"$ip":$ROOT/data/ || exit 1
  for n in ${NODES[$v]}; do
    $SSH swarm@"$ip" "mkdir -p $ROOT/nodes/$n"
    rsync -a -e "$SSH" --delete "$L/fleet/nodes/$n/corpus" swarm@"$ip":$ROOT/nodes/"$n"/ || exit 1
  done
  $SSH swarm@"$ip" "cat > fleet-az-rust.env" <<EOF
export FLEET_ROOT=$ROOT FLEET_TAG=$FTAG FLEET_NODE=rust FLEET_RUST_BIN=$ROOT/rust/aligner FLEET_RUST_MODEL=$ROOT/rust/model
export FLEET_NO_SIGNUPS=$NO_SIGNUPS FLEET_CPUS=$RUST_CPUS FLEET_INDEX_PARALLEL=$INDEX_PARALLEL PYTHONUNBUFFERED=1
export MALLOC_ARENA_MAX=2 FLEET_MAX_USED_PCT=88 FLEET_SETTLE_S=45 FLEET_SWAP_SLACK_MB=300
FLEET=\$HOME/swarm-fleet/venv/bin/python
EOF
  say "$v has its data"
) & pids+=($!); done
for p in "${pids[@]}"; do wait "$p" || { say "sending failed"; exit 1; }; done; pids=()
for v in "${VMS[@]}"; do
  $SSH swarm@"${IP[$v]}" "test -f fleet-az-rust.env && test -d $ROOT/nodes/$(echo "${NODES[$v]}" | cut -d' ' -f1)/corpus/lotte" || { say "$v incomplete"; exit 1; }
  P=$($SSH swarm@"${IP[$v]}" "$ROOT/rust/aligner secrets-protocol" 2>&1)
  [ "$P" = "tidani-secrets/1" ] || { say "$v can't run the binary: $P"; exit 1; }
done
say "the binary runs on the VMs"

say "reusing the accounts and registrations of $FTAG from fleet-a"
rm -rf "$L/az-rust-run"
rsync -a -e "$SSH" --exclude '*.pid' swarm@"${IP[fleet-a]}":$ROOT/run/ "$L/az-rust-run/" || { say "no run/ on fleet-a"; exit 1; }
# provision.py named the team after the tag: the state must be that run's.
TEAM=$(python3 -c "import json,sys; print(json.load(open(sys.argv[1])).get('team', ''))" "$L/az-rust-run/state.json" 2>/dev/null)
[ "$TEAM" = "fleet-$FTAG" ] || { say "fleet-a's run/ is for team '$TEAM', not tag $FTAG"; exit 1; }
for v in "${VMS[@]}"; do
  # Old pid files would name whatever process has that number now.
  $SSH swarm@"${IP[$v]}" "rm -f $ROOT/run/*.pid" || exit 1
  [ "$v" = fleet-a ] || rsync -a -e "$SSH" "$L/az-rust-run/" swarm@"${IP[$v]}":$ROOT/run/ || exit 1
done
on fleet-a reuse 900 "cd ~/swarm/e2e/multinode && \$FLEET reuse_check.py $ALL" || { say "the earlier run's accounts can't be reused: see az-reuse.log"; exit 1; }
$SSH swarm@"${IP[fleet-a]}" "tail -1 az-reuse.log" | cut -c1-160

if [ "$REINDEX" = 1 ]; then
  # An index from an older binary may have another format_version, which the node refuses to open.
  say "removing the earlier runs' Rust indexes (REINDEX=1)"
  # index_nodes.py skips a node listed under indexed_rust in run/state.json: forget those too.
  for v in "${VMS[@]}"; do
    $SSH swarm@"${IP[$v]}" "rm -rf $ROOT/nodes/*/rust/.swarm/aligner/index && python3 -c 'import json,sys; p=sys.argv[1]; s=json.load(open(p)); s[\"indexed_rust\"]={}; json.dump(s,open(p,\"w\"),indent=1)' $ROOT/run/state.json" || exit 1
  done
fi
say "indexing (each node embeds its own corpus)"
for v in "${VMS[@]}"; do on "$v" index 10800 "cd ~/swarm/e2e/multinode && FLEET_CPUS= \$FLEET index_nodes.py ${NODES[$v]}" & pids+=($!); done
for p in "${pids[@]}"; do wait "$p" || { say "indexing failed"; exit 1; }; done; pids=()
for v in "${VMS[@]}"; do $SSH swarm@"${IP[$v]}" "grep -h seconds az-index.log" | cut -c1-200; done
credits

say "starting nodes"
for v in "${VMS[@]}"; do
  $SSH swarm@"${IP[$v]}" "setsid nohup bash -c 'while :; do A=\$(awk \"/MemAvailable/{print int(\\\$2/1024)}\" /proc/meminfo); echo \"\$(date +%T) \$A MB \$(cut -d\" \" -f1 /proc/loadavg)\" >> az-memory.log; if [ \$A -lt 1200 ]; then echo LOW >> az-memory.log; pkill -9 -f \"$NODE_PATTERN\"; exit; fi; sleep 5; done' > /dev/null 2>&1 < /dev/null &"
  on "$v" start 1500 "cd ~/swarm/e2e/multinode && \$FLEET start_fleet.py ${NODES[$v]}" & pids+=($!)
done
for p in "${pids[@]}"; do wait "$p" || say "a start step failed"; done; pids=()
$SSH swarm@"${IP[fleet-a]}" "tail -2 az-start.log" | cut -c1-150
for v in "${VMS[@]}"; do echo "$v: $($SSH swarm@"${IP[$v]}" "ps -o rss= -C aligner | awk '{s+=\$1; n++} END{printf \"%d nodes, %d MB RSS in all\", n, s/1024}'; free -m | awk 'NR==2{print \", \"\$7\" MB available\"}'")"; done

# Indexing and starting need no LLM: only the tests do. The VMs run (and cost) while this waits.
say "waiting for the testing server (start it now; up to ${LLM_WAIT_MIN} min)"
for i in $(seq 1 $((LLM_WAIT_MIN * 6))); do
  H=$(curl -s -m8 $LLM); echo "$H" | grep -q '"qwen3.5:4b":"up"' && echo "$H" | grep -q '"reranker":"up"' && break
  [ "$i" = $((LLM_WAIT_MIN * 6)) ] && { say "testing server never came up"; exit 1; }
  sleep 10
done
say "llm up: $H"

say "tests"
for t in $TESTS; do
  say "test $t"
  n=${t%%:*}; on fleet-a "test-$n" 5400 "cd ~/swarm/e2e/multinode && \$FLEET tests.py $STAGE $t" || say "test $t did not finish cleanly"
  $SSH swarm@"${IP[fleet-a]}" "grep -E '^\[(PASS|FAIL|NOT RUN|INCONCLUSIVE)\]' az-test-$n.log" | cut -c1-170
done
credits
say "all tests ended"
