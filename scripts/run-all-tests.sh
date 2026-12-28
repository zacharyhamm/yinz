#!/usr/bin/env bash
#
# Run the local merge checks and optional Docker suites, and summarise what broke.
#
# Each gate runs even if an earlier one failed — a red build should not hide a
# test failure you also need to know about. The one exception is a gate that
# names a prerequisite: the docker suites are skipped when the gate that stands
# their containers up did not pass, since there is nothing for them to talk to.
# The exit code is non-zero if any gate failed.
#
#   scripts/run-all-tests.sh              # build and local merge checks
#   scripts/run-all-tests.sh --skip-build # straight to the tests
#   scripts/run-all-tests.sh --with-e2e   # add the dockerized e2e suite
#   scripts/run-all-tests.sh --with-remote # add the remote-pane suite (real ssh)
#   scripts/run-all-tests.sh --with-ignored # both Docker suites
#
# Logs land in target/test-logs/<timestamp>/ — one file per gate, plus
# summary.txt. The path is printed at the end.

set -uo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1

skip_build=0
with_e2e=0
with_remote=0
for arg in "$@"; do
  case "$arg" in
    --skip-build) skip_build=1 ;;
    --with-e2e) with_e2e=1 ;;
    --with-remote) with_remote=1 ;;
    # Other ignored tests need their own fixtures, including real desktop sessions.
    --with-ignored) with_e2e=1; with_remote=1 ;;
    -h|--help) awk 'NR>1 && /^#/ {sub(/^# ?/, ""); print; next} NR>1 {exit}' \
      "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown argument: $arg (try --help)" >&2; exit 2 ;;
  esac
done

log_dir="target/test-logs/$(date +%Y%m%d-%H%M%S)"
mkdir -p "$log_dir" || exit 1
summary="$log_dir/summary.txt"

# Gates in CI's order, each as "name<TAB>command" — plus an optional third field
# naming a gate this one needs to have passed. See the loop below.
gates=()
[[ $skip_build -eq 0 ]] && gates+=("build	cargo x build")
gates+=("ci-check	cargo x ci check")
# Prepare the mounted artifacts before starting the guest. A failed build
# must not leave a test talking to a stale guest from an earlier run.
[[ $with_e2e -eq 1 ]] && gates+=(
  "e2e-build	cargo x ci e2e --build"
  "e2e-up	docker compose up -d --build --wait	e2e-build"
  "e2e	cargo x ci e2e --test tests::e2e::	e2e-up"
)
[[ $with_remote -eq 1 ]] && gates+=(
  "remote-test-build	cargo x remote-test --build"
  "remote-test	cargo x remote-test --test	remote-test-build"
)

failed=()
skipped=()
printf 'Test run: %s\n\n' "$(date)" | tee "$summary"

gate_unavailable() {
  local name
  for name in ${failed[@]+"${failed[@]}"} ${skipped[@]+"${skipped[@]}"}; do
    [[ "$name" == "$1" ]] && return 0
  done
  return 1
}

for gate in "${gates[@]}"; do
  IFS=$'\t' read -r name command needs <<< "$gate"
  log="$log_dir/$name.log"

  if [[ -n "${needs:-}" ]] && gate_unavailable "$needs"; then
    skipped+=("$name")
    printf '=== %-18s SKIP (needs %s)\n' "$name" "$needs"
    printf '    SKIP  %-18s       (prerequisite %s unavailable)\n' "$name" "$needs" >> "$summary"
    continue
  fi

  printf '=== %-18s %s\n' "$name" "$command"
  start=$SECONDS
  # A real pipe rather than process substitution: tee is finished, and the log
  # fully flushed, before the grep below reads it back.
  read -r -a argv <<< "$command"
  "${argv[@]}" 2>&1 | tee "$log"
  status=$?
  elapsed=$((SECONDS - start))

  if [[ $status -eq 0 ]]; then
    printf '    PASS  %-18s %3ds  %s\n' "$name" "$elapsed" "$log" >> "$summary"
  else
    failed+=("$name")
    printf '    FAIL  %-18s %3ds  (exit %d)  %s\n' \
      "$name" "$elapsed" "$status" "$log" >> "$summary"
    # The lines worth reading first, so the summary is usable on its own.
    {
      printf '\n--- %s: what went wrong ---\n' "$name"
      grep -E "test result: FAILED|^ *FAIL \[|^error(\[|:)|panicked at|assertion .*failed" \
        "$log" | head -40
      printf -- '--- end %s ---\n\n' "$name"
    } >> "$summary"
  fi
done

printf '\n' | tee -a "$summary"
if [[ ${#failed[@]} -eq 0 ]]; then
  printf 'All %d gates passed.\n' "${#gates[@]}" | tee -a "$summary"
  exit_code=0
else
  printf '%d of %d gates FAILED: %s\n' \
    "${#failed[@]}" "${#gates[@]}" "${failed[*]}" | tee -a "$summary"
  exit_code=1
fi
if [[ ${#skipped[@]} -gt 0 ]]; then
  printf '%d skipped for a failed prerequisite: %s\n' \
    "${#skipped[@]}" "${skipped[*]}" | tee -a "$summary"
fi
printf 'Logs: %s\n' "$log_dir" | tee -a "$summary"

exit "$exit_code"
