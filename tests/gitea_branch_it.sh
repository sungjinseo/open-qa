#!/usr/bin/env bash
# Gitea 1.26.4: [[branch]] rules, merge-base new code and the gate summary. Uses the image qualgate:dev.
set -euo pipefail
export MSYS_NO_PATHCONV=1
. "$(dirname "$0")/lib/gitea_local.sh"
IMAGE="${QUALGATE_IMAGE:-qualgate:dev}"
tmp=""
native() { (cd "$1" && (pwd -W 2>/dev/null || pwd)); }
cleanup() {
  gitea_local_cleanup
  [ -z "$tmp" ] || {
    docker run --rm --user 0 -v "$(native "$tmp"):/cleanup" --entrypoint sh "$IMAGE" -c 'chmod -R 777 /cleanup' >/dev/null 2>&1 || true
    rm -rf "$tmp"
  }
}
trap cleanup EXIT

gitea_local_start gitea/gitea:1.26.4 qg-branch-it
gitea_local_admin_user qg qgpass1234
ADMIN="$(gitea_local_token qg admin all)"
for r in cfg demo; do
  curl -sf -H "Authorization: token $ADMIN" -H 'Content-Type: application/json' \
    -d "{\"name\":\"$r\",\"default_branch\":\"main\"}" "localhost:$PORT/api/v1/user/repos" >/dev/null
done
# A native path (C:/... on Git Bash) works for bash, git and docker without path conversion.
tmp="$(native "$(mktemp -d)")"; chmod 777 "$tmp"
cfg="$tmp/cfg"; demo="$tmp/demo"; mkdir -p "$cfg/rulesets" "$cfg/projects/qg" "$demo"
printf 'http://qg:qgpass1234@localhost:%s\nhttp://qg:qgpass1234@%s:3000\n' "$PORT" "$GITEA" > "$tmp/.git-credentials"
cred="$(native "$tmp")/.git-credentials"
push() { git -c credential.helper= -c credential.helper="store --file=$cred" -C "$1" push -q origin "$2"; }
commit() { git -C "$1" add -A; git -C "$1" -c user.email=qg@example.test -c user.name=qg commit -qm "$2"; }
expect() { [ "$2" = "$3" ] && echo "ok: $1" || { echo "FAIL: $1 expected=$3 actual=$2"; exit 1; }; }

printf 'schema = 1\ndefault_ruleset = "standard"\n' > "$cfg/qualgate.toml"
printf 'schema = 1\nname = "standard"\n\n[languages.python]\nenabled = true\n' > "$cfg/rulesets/standard.toml"
cat > "$cfg/projects/qg/demo.toml" <<'TOML'
schema = 1
repo = "qg/demo"
ruleset = "standard"

[[gate]]
metric = "new_issues"
op = "gt"
value = 0

[[branch]]
pattern = "feature/*"
new_code = "merge-base"

[[branch.gate]]
metric = "new_issues"
op = "gt"
value = 1

[[branch.gate]]
metric = "new_hotspots_reviewed"
op = "lt"
value = 100

[[branch]]
pattern = "lost/*"
new_code = "merge-base"
new_code_base = "nope"
TOML
git -C "$cfg" init -qb main; commit "$cfg" config
git -C "$cfg" remote add origin "http://localhost:$PORT/qg/cfg.git"; push "$cfg" main

git -C "$demo" init -qb main
echo 'value = 1' > "$demo/app.py"; git -C "$demo" add -A
GIT_AUTHOR_DATE='2020-01-01T00:00:00Z' GIT_COMMITTER_DATE='2020-01-01T00:00:00Z' \
  git -C "$demo" -c user.email=qg@example.test -c user.name=qg commit -qm old
# Recent main change with two issues: new code for the 30-day window, not for the feature branch.
printf 'eval(input())\nexec(input())\n' > "$demo/main_only.py"; commit "$demo" 'recent main change'
fork="$(git -C "$demo" rev-parse HEAD)"
git -C "$demo" remote add origin "http://localhost:$PORT/qg/demo.git"; push "$demo" main
git -C "$demo" checkout -qb feature/a
printf 'exec(input())\n' > "$demo/feature.py"; commit "$demo" feature; push "$demo" feature/a
git -C "$demo" branch lost/a; push "$demo" lost/a

run_flow() { # branch
  out="$tmp/out-${1//\//-}"; mkdir -p "$out"; chmod 777 "$out"
  git -C "$demo" checkout -q "$1"
  # Shallow single-branch workspace, like the pipeline's code-fetch.
  local src="$out/src"
  git -c credential.helper= -c credential.helper="store --file=$cred" clone -q --depth 1 --branch "$1" "http://localhost:$PORT/qg/demo.git" "$src"
  cp "$tmp/.git-credentials" "$out/.git-credentials"; chmod 644 "$out/.git-credentials"
  local o; o="$(native "$out")"
  local env=(-e GITEA_URL="http://$GITEA:3000" -e QUALGATE_GIT_CREDENTIALS=/out/.git-credentials)
  # History (and its credential file) stays inside the container: a Windows bind mount does not allow chmod.
  docker run --rm --network "$NET" -v "$o:/out" "${env[@]}" "$IMAGE" fetch-config --repo qg/demo --branch "$1" \
    --commit "$(git -C "$demo" rev-parse HEAD)" --config-repo qg/cfg --ref main --out /out/config --history-dir /tmp/work/history
  docker run --rm --network none -v "$o:/out" -e QUALGATE_BRANCH="$1" "$IMAGE" scan --src /out/src --config /out/config --out /out
  docker run --rm --network "$NET" -v "$o:/out" "${env[@]}" "$IMAGE" publish --repo qg/demo --out /out \
    --gate-result /out/gate --summary-result /out/summary --fail-on-gate false
  cat "$out/summary"; echo
}
has() { [[ "$(cat "$out/summary")" == *"$2"* ]] && echo "ok: $1" || { echo "FAIL: $1: missing $2"; exit 1; }; }
issues() { curl -sf -H "Authorization: token $ADMIN" "localhost:$PORT/api/v1/repos/qg/demo/issues?state=all&type=issues" | tr -d ' \n' | grep -o '"number":' | wc -l | tr -d ' '; }

run_flow feature/a
expect 'feature gate uses the relaxed rule' "$(cat "$out/gate")" passed
has 'feature measured from the fork commit' "\"matched\":\"feature/*\",\"new_code\":{\"mode\":\"merge-base\",\"base\":\"$fork\",\"target\":\"main\"}"
has 'only the feature change is new' '"metric":"new_issues","op":"gt","value":1,"actual":1,"status":"passed"'
has 'hotspot condition skipped off the default branch' '"status":"skipped","reason":"not_default_branch"'
expect 'feature creates no issues' "$(issues)" 0

run_flow lost/a
has 'missing target is unmeasured, not 30 days' '"new_code":{"mode":"merge-base","base":null,"target":"nope"}'
has 'missing target reason' '"reason":"new_code_unavailable"'

run_flow main
expect 'main keeps the strict gate' "$(cat "$out/gate")" failed
has 'main has no branch rule' '"matched":null,"new_code":{"mode":"days"'
has 'main counts the recent change' '"actual":2,"status":"failed"'
expect 'main creates the summary issue' "$(issues)" 1
echo 'Branch rule integration passed.'
