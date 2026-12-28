#!/bin/sh
# Starts a DBlazar binary on a virtual screen and checks that its window appears and that it
# is still running a few seconds later.    packaging/linux/smoke-test.sh <binary>
# Needs: xvfb, xauth, x11-utils, and a Vulkan or OpenGL driver (mesa-vulkan-drivers renders on the CPU).
set -eu
XDG_CONFIG_HOME="$(mktemp -d)"
export XDG_CONFIG_HOME binary="$1"
trap 'rm -rf "$XDG_CONFIG_HOME"' EXIT
# No Wayland: the window must land on the virtual X screen.
env -u WAYLAND_DISPLAY xvfb-run -a -s "-screen 0 1440x900x24" sh -euc '
    "$binary" &
    pid=$!
    for _ in $(seq 30); do
        # By window class: xwininfo cannot print the UTF-8 title in the C locale.
        if xwininfo -root -tree | grep -q "\"dblazar\")"; then
            sleep 5
            kill -0 "$pid" # fails the test if it crashed after opening
            kill "$pid"
            echo "ok: the window opened and stayed up"
            exit
        fi
        kill -0 "$pid"
        sleep 1
    done
    echo "no DBlazar window after 30 s" >&2
    kill "$pid"
    exit 1
'
