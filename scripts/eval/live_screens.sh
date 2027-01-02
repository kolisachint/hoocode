#!/usr/bin/env bash
# The terminal app with a real model, in tmux: turns Web and Browser on in /settings, asks a
# question, answers the permission question, turns them off again, and prints each screen.
# Needs tmux and OPENCODE_API_KEY. Run by .github/workflows/live-tools.yml after live_tools.py.
#
#   scripts/eval/live_screens.sh [path to hoocode]
set -euo pipefail

bin="${1:-target/debug/hoocode}"
model="opencode-go/muse-ember-1.1"
root="$(mktemp -d /tmp/ls-XXXXXX)"
session="hoocode-live-$$"
trap 'tmux kill-session -t "$session" 2>/dev/null || true; rm -rf "$root"' EXIT
mkdir -p "$root/home/.hoocode" "$root/work"
echo '{"tips":{"enabled":false},"enableImage":false,"enableVideo":false}' >"$root/home/.hoocode/settings.json"

keys() { tmux send-keys -t "$session" "$@"; }
screen() { tmux capture-pane -t "$session" -p; }
show() {
    echo "== $1"
    screen | sed -e 's/[[:space:]]*$//' | cat -s
}
# wait_for <seconds> <pattern>: until the screen shows the pattern.
wait_for() {
    local end=$((SECONDS + $1))
    until screen | grep -Eq -- "$2"; do
        if ((SECONDS >= end)); then
            show "never saw: $2"
            exit 1
        fi
        sleep 0.5
    done
}
open_tools() {
    keys "/settings"
    sleep 1
    keys Enter
    sleep 1.5
    keys Enter
    wait_for 10 '\[group\] Web'
}
close_settings() {
    keys Escape
    sleep 1
    keys Escape
    sleep 1
}

# The key goes through the environment of the tmux server, so it is in no command line.
env HOME="$root/home" TERM=xterm-256color LANG=C.UTF-8 \
    tmux new-session -d -s "$session" -x 130 -y 42 -c "$root/work" "$bin --model $model"
wait_for 30 'muse-ember|Muse Ember'
show "start"

open_tools
show "tools, as installed"
screen | grep -Eq '\[group\] Web +off'
screen | grep -Eq '\[group\] Browser +off'
keys Space
sleep 1
keys Down
sleep 0.5
keys Space
sleep 1
show "web and browser switched on"
screen | grep -Eq '\[group\] Web +on'
screen | grep -Eq '\[group\] Browser +on'
close_settings

keys "What is the heading on https://example.com/ ?"
sleep 0.5
keys Enter
wait_for 90 'Allow WebFetch'
show "the question"
keys 1
wait_for 90 'Example Domain'
wait_for 90 'done ·'
show "the answer"

open_tools
keys Space
sleep 1
keys Down
sleep 0.5
keys Space
sleep 1
screen | grep -Eq '\[group\] Web +off'
screen | grep -Eq '\[group\] Browser +off'
close_settings
keys "Read https://example.org/ and give me its heading."
sleep 0.5
keys Enter
sleep 2
wait_for 90 'done ·|Allow '
sleep 1
show "switched off again"
if screen | grep -q 'Allow WebFetch'; then
    echo "WebFetch is still offered"
    exit 1
fi
echo "== passed"
