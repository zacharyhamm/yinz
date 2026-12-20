#!/bin/sh
set -eu
git=/usr/bin/git
if [ ! -d "$HOME/repo/.git" ]; then
  "$git" init -qb main "$HOME/repo"
  "$git" -C "$HOME/repo" config user.name fixture
  "$git" -C "$HOME/repo" config user.email fixture@example.test
  printf base > "$HOME/repo/file"
  "$git" -C "$HOME/repo" add file
  "$git" -C "$HOME/repo" commit -qm base
  "$git" -C "$HOME/repo" worktree add -qb topic "$HOME/topic"
  printf unmerged > "$HOME/topic/file"
  "$git" -C "$HOME/topic" commit -qam topic
  if [ ! -e "$HOME/unmerged" ]; then
    "$git" -C "$HOME/repo" merge -q --ff-only topic
  fi
  base=main
  if [ -e "$HOME/trunk" ]; then
    "$git" -C "$HOME/repo" branch -m main trunk
    base=trunk
    mkdir -p "$HOME/repo/.yinz"
    printf 'agent_exit { default_branch "trunk"; }' > "$HOME/repo/.yinz/agent-exit.kdl"
  fi
  if [ -e "$HOME/remote" ]; then
    "$git" init --bare -q "$HOME/origin.git"
    "$git" -C "$HOME/repo" remote add origin "$HOME/origin.git"
    base_head=$("$git" -C "$HOME/repo" rev-parse topic^)
    "$git" -C "$HOME/origin.git" fetch -q "$HOME/repo" "$base_head:refs/heads/$base"
    "$git" -C "$HOME/repo" fetch -q origin
    if [ -e "$HOME/remote-merged" ]; then
      "$git" -C "$HOME/origin.git" fetch -q "$HOME/repo" "topic:refs/heads/$base"
    fi
    if [ -e "$HOME/fetch-fails" ]; then
      "$git" -C "$HOME/repo" update-ref "refs/remotes/origin/$base" topic
      "$git" -C "$HOME/repo" remote set-url origin "$HOME/missing.git"
    fi
  fi
  if [ -e "$HOME/missing-local" ]; then
    "$git" -C "$HOME/repo" checkout -q --detach
    "$git" -C "$HOME/repo" branch -q -D "$base"
  fi
  [ ! -e "$HOME/dirty-tracked" ] || printf dirty > "$HOME/topic/file"
  [ ! -e "$HOME/dirty-untracked" ] || printf dirty > "$HOME/topic/untracked"
  if [ -e "$HOME/dirty-staged" ]; then
    printf staged > "$HOME/topic/file"
    "$git" -C "$HOME/topic" add file
  fi
fi
if [ "${3:-}" = fetch ] && [ -e "$HOME/change-during-fetch" ]; then
  printf dirty > "$HOME/topic/during-fetch"
fi
exec "$git" "$@"
