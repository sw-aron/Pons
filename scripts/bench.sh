#!/usr/bin/env bash
# Benchmarks Pons on a big repo and compares the results to the targets in
# docs/SPEC.md ("Scale targets"). Prints a Markdown table to stdout and writes
# $WORK/bench.json.
#
# Env:
#   REPO_URL  repo to clone (default: the Linux kernel)
#   DEPTH     clone depth; 0 means a full clone (default: 1)
#   WORK      scratch directory (default: a fresh mktemp dir)
#   PONS      pons binary: a path, "pons" (on PATH, default), or "build" to
#             run `cargo build --release -p pons-cli -p pons-daemon` and use that
#   PONSD     ponsd binary for the daemon measurements (default: next to
#             $PONS, else on PATH); "skip" leaves them out
#   DISK_TARGET_MB  max real disk growth per new lane for a pass (default: 64)
#   SCOPE     glob for the scoped-lane row (default: the first tracked
#             top-level folder not starting with a dot, as `<folder>/**`)
#
# Lanes it makes: bench-a (default: copy-on-write where the file system
# supports it), bench-b (PONS_COW=off: a full checkout, what a file system
# without reflinks gets) and bench-s (default, scoped to $SCOPE). For each it
# records the time, the `df` delta, `du`, `pons lane cost` and the
# PONS_TIMING phases of `lane new`.
set -euo pipefail

REPO_URL="${REPO_URL:-https://github.com/torvalds/linux.git}"
DEPTH="${DEPTH:-1}"
PONS="${PONS:-pons}"
DISK_TARGET_MB="${DISK_TARGET_MB:-64}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [ "$PONS" = build ]; then
  (cd "$ROOT" && cargo build --release -p pons-cli -p pons-daemon) >&2
  PONS="$ROOT/target/release/pons"
fi
if [ -z "${PONSD:-}" ]; then
  if [ -x "$(dirname "$(command -v "$PONS" || echo "$PONS")")/ponsd" ]; then
    PONSD="$(dirname "$(command -v "$PONS" || echo "$PONS")")/ponsd"
  else
    PONSD=ponsd
  fi
fi
command -v "$PONS" >/dev/null 2>&1 || [ -x "$PONS" ] || { echo "pons binary not found: $PONS" >&2; exit 1; }

WORK="${WORK:-$(mktemp -d "${TMPDIR:-/tmp}/pons-bench.XXXXXX")}"
mkdir -p "$WORK"
WORK="$(cd "$WORK" && pwd)"
REPO="$WORK/repo"
export PONS_HOME="$WORK/home"
export PONS_DAEMON=off
mkdir -p "$PONS_HOME"
rm -rf "$REPO"

now_ms() {
  if [ -n "${EPOCHREALTIME:-}" ]; then
    local t="${EPOCHREALTIME/[.,]/}"
    echo $((t / 1000))
  elif command -v perl >/dev/null 2>&1; then
    perl -MTime::HiRes=time -e 'printf "%d\n", time() * 1000'
  else
    python3 -c 'import time; print(int(time.time() * 1000))'
  fi
}

free_kb() { df -Pk "$WORK" | awk 'NR == 2 { print $4 }'; }

LAST_MS=0
timed() {
  local start end
  start=$(now_ms)
  "$@" >&2
  end=$(now_ms)
  LAST_MS=$((end - start))
}

verdict() { # value_ms target_ms
  if [ "$1" -lt "$2" ]; then echo pass; else echo miss; fi
}

fs_type() {
  case "$(uname -s)" in
    Darwin) mount | awk -v p="$WORK" 'BEGIN{best=""} { if (index(p, $3) == 1 && length($3) >= length(best)) { best=$3; t=$4 } } END { gsub(/[()]/, "", t); gsub(/,.*/, "", t); print t }' ;;
    *) df -PT "$WORK" 2>/dev/null | awk 'NR == 2 { print $2 }' ;;
  esac
}
FS="$(fs_type || true)"

echo "== bench: $REPO_URL depth=$DEPTH work=$WORK fs=${FS:-unknown}" >&2

CLONE_ARGS=()
if [ "$DEPTH" != 0 ]; then CLONE_ARGS=(--depth "$DEPTH"); fi
timed git clone --quiet ${CLONE_ARGS[@]+"${CLONE_ARGS[@]}"} "$REPO_URL" "$REPO"
CLONE_MS=$LAST_MS
FILES=$(git -C "$REPO" ls-files | wc -l | tr -d ' ')
REPO_KB=$(du -sk "$REPO" | awk '{ print $1 }')

git -C "$REPO" config user.name "pons-bench"
git -C "$REPO" config user.email "bench@example.invalid"
# The bench measures Pons, not the repo's own checks: without this a repo
# that requires checks before landing (Pons itself) can't land bench-a.
if [ -f "$REPO/pons.toml" ]; then
  git -C "$REPO" rm --quiet pons.toml
  git -C "$REPO" commit --quiet -m "bench: no landing checks"
fi

timed "$PONS" -C "$REPO" init --lanes-dir "$WORK/lanes"
INIT_MS=$LAST_MS
"$PONS" -C "$REPO" authority local >/dev/null

lane_path() { "$PONS" -C "$REPO" lane show "$1" --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["path"])'; }

# `pons lane cost <lane> --json`, that lane's entry, compact.
lane_cost_json() {
  "$PONS" -C "$REPO" lane cost "$1" --json |
    python3 -c 'import json,sys; print(json.dumps(json.load(sys.stdin)["lanes"][0], separators=(",", ":")))'
}

# The PONS_TIMING lines in a stderr capture, as a JSON list.
timing_json() {
  python3 -c '
import json, sys
print(json.dumps([l.strip() for l in open(sys.argv[1]) if l.startswith("pons timing ")]))
' "$1"
}

create_lane() { # name [lane new args...] -> sets LAST_MS, LANE_FREE_KB, LANE_DU_KB, LANE_DIR, LANE_COST, LANE_TIMING, COST_MS
  local name="$1" before after err start end
  shift
  err="$WORK/lane-new-$name.err"
  sync
  before=$(free_kb)
  start=$(now_ms)
  PONS_TIMING=1 "$PONS" -C "$REPO" lane new "$name" -i "bench" "$@" >/dev/null 2>"$err" || { cat "$err" >&2; return 1; }
  end=$(now_ms)
  LAST_MS=$((end - start))
  grep "pons timing" "$err" >&2 || true
  sync
  after=$(free_kb)
  LANE_FREE_KB=$((before - after))
  LANE_DIR="$(lane_path "$name")"
  LANE_DU_KB=$(du -sk "$LANE_DIR" | awk '{ print $1 }')
  LANE_TIMING="$(timing_json "$err")"
  start=$(now_ms)
  LANE_COST="$(lane_cost_json "$name")"
  end=$(now_ms)
  COST_MS=$((end - start))
}

create_lane bench-a
LANE_A_MS=$LAST_MS; LANE_A_FREE_KB=$LANE_FREE_KB; LANE_A_DU_KB=$LANE_DU_KB; LANE_A_DIR="$LANE_DIR"
LANE_A_COST="$LANE_COST"; LANE_A_TIMING="$LANE_TIMING"; COST_A_MS=$COST_MS

# Where the mount table didn't say (macOS paths through a firmlink like
# /tmp), the file system `pons lane cost` saw.
if [ -z "$FS" ]; then
  FS="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("filesystem") or "")' "$LANE_A_COST")"
fi

PONS_COW=off create_lane bench-b
LANE_B_MS=$LAST_MS; LANE_B_FREE_KB=$LANE_FREE_KB; LANE_B_DU_KB=$LANE_DU_KB
LANE_B_COST="$LANE_COST"; LANE_B_TIMING="$LANE_TIMING"

# (awk reads to the end: stopping early would kill git with SIGPIPE, which
# pipefail turns into a failed bench.)
if [ -z "${SCOPE:-}" ]; then
  SCOPE="$(git -C "$REPO" ls-files | awk -F/ 'NF > 1 && $1 !~ /^\./ && !found { print $1; found = 1 }')/**"
fi
# Tracked files the scope covers (a `<folder>/**` scope by prefix, any
# other by a shell-style match; only a guide to how much it leaves out).
SCOPE_FILES=$(git -C "$REPO" ls-files | python3 -c '
import fnmatch, sys
g = sys.argv[1]
pre = g[:-2] if g.endswith("/**") else None
print(sum(1 for l in sys.stdin if (l.startswith(pre) if pre else fnmatch.fnmatch(l.strip(), g))))
' "$SCOPE")
create_lane bench-s --scope "$SCOPE"
LANE_S_MS=$LAST_MS; LANE_S_FREE_KB=$LANE_FREE_KB; LANE_S_DU_KB=$LANE_DU_KB
LANE_S_COST="$LANE_COST"; LANE_S_TIMING="$LANE_TIMING"

timed "$PONS" -C "$LANE_A_DIR" snapshot
SNAP_NOOP_MS=$LAST_MS

# Not a .gitignore: changing one makes even a watched snapshot scan everything.
TARGET_FILE="$(git -C "$LANE_A_DIR" ls-files | grep -v '\.gitignore$' | sed -n 1p)"
echo "pons bench edit $(date +%s)" >> "$LANE_A_DIR/$TARGET_FILE"
timed "$PONS" -C "$LANE_A_DIR" snapshot
SNAP_EDIT_MS=$LAST_MS

timed "$PONS" -C "$REPO" land bench-a
LAND_MS=$LAST_MS

# The same snapshots through ponsd, whose file watcher tells the snapshot
# which paths changed (issue #12). Each is the full `pons snapshot` command,
# process start included. A long debounce keeps the daemon's own
# auto-snapshots out of the way.
D_FIRST_MS=null; D_NOOP_MS=null; D_EDIT_MS=null; V_D_NOOP=skipped
if [ "$PONSD" != skip ] && { command -v "$PONSD" >/dev/null 2>&1 || [ -x "$PONSD" ]; }; then
  LANE_B_DIR="$(lane_path bench-b)"
  # Unix socket paths are short (104 bytes on macOS); $WORK may be long.
  SOCK_DIR="$(mktemp -d /tmp/ponsd-bench.XXXXXX)"
  SOCK="$SOCK_DIR/s"
  PONS_TIMING=1 "$PONSD" --socket "$SOCK" --debounce-ms 10000 2>"$WORK/ponsd.log" &
  PONSD_PID=$!
  trap 'kill "$PONSD_PID" 2>/dev/null || true; rm -rf "$SOCK_DIR"' EXIT
  for _ in $(seq 1 100); do [ -S "$SOCK" ] && break; sleep 0.1; done
  dsnap() { PONS_DAEMON=require PONS_SOCKET="$SOCK" "$PONS" -C "$LANE_B_DIR" snapshot; }
  timed dsnap
  D_FIRST_MS=$LAST_MS
  runs=()
  for _ in 1 2 3 4 5; do
    timed dsnap
    runs+=("$LAST_MS")
  done
  D_NOOP_MS=$(printf '%s\n' "${runs[@]}" | sort -n | sed -n 3p)
  echo "pons bench daemon edit $(date +%s)" >> "$LANE_B_DIR/$TARGET_FILE"
  timed dsnap
  D_EDIT_MS=$LAST_MS
  V_D_NOOP=$(verdict "$D_NOOP_MS" 200)
  kill "$PONSD_PID" 2>/dev/null || true
  wait "$PONSD_PID" 2>/dev/null || true
  rm -rf "$SOCK_DIR"
  trap - EXIT
  echo "== ponsd snapshot timings (PONS_TIMING):" >&2
  grep "pons timing snapshot" "$WORK/ponsd.log" | tail -3 >&2 || true
else
  echo "== ponsd not found ($PONSD); skipping the daemon measurements" >&2
fi

mb() { awk -v k="$1" 'BEGIN { printf "%.1f", k / 1024 }'; }

cost_rows() {
  python3 - "$LANE_A_COST" "$LANE_B_COST" "$LANE_S_COST" <<'PYEOF'
import json, sys
def mb(b):
    if b is None:
        return "n/a"
    return f"{b / 1048576:.1f} MB" if b >= 1048576 else f"{b / 1024:.0f} KB"
print("| `pons lane cost` | files | folders | data | allocated | its own | blocks shared | jj stat cache | git index | build output |")
print("|---|---|---|---|---|---|---|---|---|---|")
for name, raw in zip(["default", "`PONS_COW=off`", "scoped"], sys.argv[1:]):
    c = json.loads(raw)
    t = c["total"]
    print(f"| {name} | {t['files']} | {t['folders']} | {mb(t['bytes'])} | {mb(t.get('allocated_bytes'))} | "
          f"{mb(t.get('private_bytes'))} | {c['blocks_shared']} | {mb(c.get('tree_state_bytes'))} | "
          f"{mb(c.get('git_index_bytes'))} | {mb(c['build_output']['bytes'])} |")
PYEOF
}

timing_rows() {
  python3 - "$LANE_A_TIMING" "$LANE_B_TIMING" "$LANE_S_TIMING" <<'PYEOF'
import json, sys
for name, raw in zip(["default", "PONS_COW=off", "scoped"], sys.argv[1:]):
    for line in json.loads(raw):
        print(f"- {name}: `{line}`")
PYEOF
}
disk_verdict() { if [ $(($1 / 1024)) -lt "$DISK_TARGET_MB" ]; then echo pass; else echo miss; fi; }

V_INIT=$(verdict "$INIT_MS" 60000)
V_LANE=$(verdict "$LANE_A_MS" 2000)
V_NOOP=$(verdict "$SNAP_NOOP_MS" 200)
V_LAND=$(verdict "$LAND_MS" 1000)
V_DISK=$(disk_verdict "$LANE_A_FREE_KB")

OS="$(uname -s) $(uname -m)"
PONS_VERSION="$("$PONS" --version 2>/dev/null || echo unknown)"

cat > "$WORK/bench.json" <<JSON
{
  "repo_url": "$REPO_URL",
  "depth": $DEPTH,
  "os": "$OS",
  "filesystem": "${FS:-unknown}",
  "pons": "$PONS_VERSION",
  "files": $FILES,
  "repo_kb": $REPO_KB,
  "results_ms": {
    "git_clone": $CLONE_MS,
    "init": $INIT_MS,
    "lane_new_default": $LANE_A_MS,
    "lane_new_cow_off": $LANE_B_MS,
    "lane_new_scoped": $LANE_S_MS,
    "lane_cost_default": $COST_A_MS,
    "snapshot_noop": $SNAP_NOOP_MS,
    "snapshot_one_file_edit": $SNAP_EDIT_MS,
    "land_one_file": $LAND_MS,
    "daemon_snapshot_first": $D_FIRST_MS,
    "daemon_snapshot_noop": $D_NOOP_MS,
    "daemon_snapshot_one_file_edit": $D_EDIT_MS
  },
  "disk_kb": {
    "lane_default_du": $LANE_A_DU_KB,
    "lane_default_free_delta": $LANE_A_FREE_KB,
    "lane_cow_off_du": $LANE_B_DU_KB,
    "lane_cow_off_free_delta": $LANE_B_FREE_KB,
    "lane_scoped_du": $LANE_S_DU_KB,
    "lane_scoped_free_delta": $LANE_S_FREE_KB
  },
  "scope": {"glob": "$SCOPE", "files": $SCOPE_FILES},
  "lane_cost": {
    "default": $LANE_A_COST,
    "cow_off": $LANE_B_COST,
    "scoped": $LANE_S_COST
  },
  "lane_new_timing": {
    "default": $LANE_A_TIMING,
    "cow_off": $LANE_B_TIMING,
    "scoped": $LANE_S_TIMING
  },
  "targets": {
    "init_ms": {"target": 60000, "verdict": "$V_INIT"},
    "lane_new_ms": {"target": 2000, "verdict": "$V_LANE"},
    "snapshot_noop_ms": {"target": 200, "verdict": "$V_NOOP"},
    "daemon_snapshot_noop_ms": {"target": 200, "verdict": "$V_D_NOOP"},
    "land_ms": {"target": 1000, "verdict": "$V_LAND"},
    "lane_disk_mb": {"target": $DISK_TARGET_MB, "verdict": "$V_DISK"}
  }
}
JSON

cat <<MD
## Pons benchmark

\`$REPO_URL\` (depth $DEPTH, $FILES files, $(mb "$REPO_KB") MB on disk) on $OS, filesystem \`${FS:-unknown}\`, $PONS_VERSION.

| Step | Result | Target | |
|---|---|---|---|
| git clone | $CLONE_MS ms | | |
| \`pons init\` | $INIT_MS ms | < 60000 ms | $V_INIT |
| \`lane new\` (default, copy-on-write if supported) | $LANE_A_MS ms | < 2000 ms | $V_LANE |
| \`lane new\` (\`PONS_COW=off\`: full checkout, as without reflinks) | $LANE_B_MS ms | | |
| \`lane new --scope '$SCOPE'\` (default; $SCOPE_FILES files in scope) | $LANE_S_MS ms | | |
| \`lane cost\` of the default lane | $COST_A_MS ms | | |
| \`snapshot\`, nothing changed (no daemon, full scan) | $SNAP_NOOP_MS ms | | |
| \`snapshot\`, one file edited (no daemon) | $SNAP_EDIT_MS ms | | |
| \`snapshot\` through ponsd, first (full scan) | $D_FIRST_MS ms | | |
| \`snapshot\` through ponsd, nothing changed (watched paths, median of 5) | $D_NOOP_MS ms | < 200 ms | $V_D_NOOP |
| \`snapshot\` through ponsd, one file edited | $D_EDIT_MS ms | | |
| \`land\`, one-file change | $LAND_MS ms | < 1000 ms | $V_LAND |

| Lane disk use | \`du\` | \`df\` free-space delta (real) | Target | |
|---|---|---|---|---|
| default | $(mb "$LANE_A_DU_KB") MB | $(mb "$LANE_A_FREE_KB") MB | ~0 (< $DISK_TARGET_MB MB) | $V_DISK |
| \`PONS_COW=off\` | $(mb "$LANE_B_DU_KB") MB | $(mb "$LANE_B_FREE_KB") MB | | |
| scoped | $(mb "$LANE_S_DU_KB") MB | $(mb "$LANE_S_FREE_KB") MB | | |

$(cost_rows)

\`du\` counts cloned files at full size on APFS, so trust the \`df\` delta,
or "its own" (blocks no other file shares) where the file system measures it.

\`lane new\` phases (PONS_TIMING, ms):

$(timing_rows)
Raw numbers: \`$WORK/bench.json\`.
MD
