#!/bin/bash
# gamescope GPU-chain test with the PATCHED waypipe (synthesized
# wp_presentation), same-machine topology:
#   weston-headless (display-side compositor)
#     <- patched waypipe client (listening on /tmp/wp-gs-local.sock)
#     <- patched waypipe server (CONNECTS to the client's socket; hosting
#        gamescope -> supertux2)
# Verify: gamescope boots (no wp_presentation rejection) and the RTX 5060
# shows up in nvidia-smi (gamescope's internal Vulkan uses the NVIDIA ICD).
#
# Run on the test HOST (not the container):
#   ssh <test-host> 'bash /volumes/lenovo/developer/host-gamescope-test.sh'
set -x
export XDG_RUNTIME_DIR=/run/user/1000
WP=/volumes/lenovo/developer/waypipe/target/release/waypipe

pkill -f "weston --backend=headless" 2>/dev/null
pkill -f "wp-gs" 2>/dev/null
pkill -x gamescope 2>/dev/null
pkill -x supertux2 2>/dev/null
sleep 1
rm -f /tmp/wp-gs-local.sock /tmp/weston-gs.log /tmp/wp-gs-client.log /tmp/wp-gs-server.log

# 1. weston-headless as the display-side compositor
setsid weston --backend=headless --width=800 --height=600 </dev/null >/tmp/weston-gs.log 2>&1 &
sleep 3
WL=$(ls -t $XDG_RUNTIME_DIR/wayland-* 2>/dev/null | head -1)
export WAYLAND_DISPLAY=$(basename "$WL")
echo "weston socket: $WAYLAND_DISPLAY"

# 2. patched waypipe client (display side) -> weston
setsid "$WP" --compress zstd -s /tmp/wp-gs-local.sock client </dev/null >/tmp/wp-gs-client.log 2>&1 &
sleep 1

# 3. patched waypipe server hosting gamescope -> supertux2.
#    NO --unlink-socket: it would remove the client's listening socket.
setsid timeout 90 "$WP" --threads 0 --compress zstd \
    --socket /tmp/wp-gs-local.sock server \
    -- env SDL_VIDEODRIVER=wayland gamescope -W 640 -H 480 -- supertux2 \
    </dev/null >/tmp/wp-gs-server.log 2>&1 &
sleep 15

echo "=== procs ==="
pgrep -af "gamescope|supertux|waypipe" | grep -v pgrep | head -8
echo "=== nvidia-smi (RTX usage!) ==="
nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv,noheader | head -6
nvidia-smi --query-gpu=utilization.gpu,memory.used --format=csv,noheader
echo "=== server log (gamescope/presentation) ==="
grep -iE "presentation|backend|error|fail|vulkan|synthes|supertux" /tmp/wp-gs-server.log | head -12
echo "=== client log tail ==="
tail -3 /tmp/wp-gs-client.log
echo "TEST_DONE"
