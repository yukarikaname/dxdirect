# waypipe wp_presentation server-side patch plan

Goal: make `gamescope` run under a waypipe **server** so the GPU-demo
route works (gamescope refuses virtual compositors without
wp_presentation: "Your Wayland compositor does NOT support
wp_presentation/presentation-time ... Falling back to X11" →
`xdg_backend: Couldn't create Wayland objects`).

Status: scoped 2026-12-24 from source recon of waypipe 0.11.3
(cloned at /volumes/lenovo/developer/waypipe; local mirror
/private/tmp/waypipe-macos). NOT yet attempted.

## Where things live (recon results)

- **Global advertisement**: the server pushes globals to apps via
  `write_evt_wl_registry_global` calls in `src/tracking.rs`
  (~lines 4374 and 4405). Adding wp_presentation = one more
  advertisement entry (interface name "wp_presentation", a version,
  a global name id).
- **Bind handling**: `(WaylandInterface::WlRegistry,
  OPCODE_WL_REGISTRY_BIND)` at `src/tracking.rs:4418`; also
  `(WlRegistry, OPCODE_WL_REGISTRY_GLOBAL)` at :4238. A
  WpPresentation bind case must create the object and emit
  `clock_id` + `started` events.
- **Generated message code already exists** in `src/wayland_gen.rs`:
  `WpPresentation` / `WpPresentationFeedback` interfaces (enum entries
  ~6948/7041), `write_evt_wp_presentation_clock_id`,
  `write_evt_wp_presentation_feedback_presented`, and the feedback
  request signature `Object(WlSurface) + NewId(WpPresentationFeedback)`
  (~line 2884). The protocol XML is vendored:
  `protocols/presentation-time.xml`.
- **Existing clock state**: `src/mainloop.rs` already tracks
  `presentation_clock: Option<libc::clockid_t>` (~lines 139-144) for
  the client-side latency measurement; the server side can reuse the
  same CLOCK_MONOTONIC assumption.

## Patch sketch (~100-200 lines, all in tracking.rs unless noted)

1. Advertise a wp_presentation global alongside the other globals
   (registry_global event near :4374).
2. On bind (:4418): create the wp_presentation object; immediately
   write `clock_id` (CLOCK_MONOTONIC = 1? use libc::CLOCK_MONOTONIC
   value per the XML) and `started` events.
3. Handle the `feedback` request (surface + new_id): create a
   wp_presentation_feedback object tied to that surface id.
4. Emit `presented` on feedback objects when frames are committed /
   presented to the client (waypipe already sees commit timing; a
   minimal implementation can emit presented with the current
   CLOCK_MONOTONIC time at frame commit, tv_sec/tv_nsec +
   disclosure rect = full surface).
5. Version negotiation: support the versions gamescope binds (check
   gamescope's requested version; presentation-time v1 subset is
   likely enough for the binding + clock + feedback lifecycle).
6. Destroy handling for both objects (generic destroy path may
   already cover it via register_generic_new_ids).

## Test plan

1. Build patched waypipe in the distrobox container (baseline build
   unblocked: bindgen-cli install + cargo build with
   lz4,zstd,dmabuf,gbmfallback; see icd/fixbuild.sh).
2. Run the patched server on the test host hosting gamescope:
   `waypipe server -- gamescope -W 800 -H 600 -- supertux2` (or a
   lighter GL app first, e.g. glmark2-es2-wayland).
3. Check: gamescope backend starts (no wp_presentation error), the
   game renders, and `nvidia-smi` shows gamescope/the game on the
   RTX 5060 (gamescope's internal Vulkan uses the NVIDIA ICD -
   vulkaninfo inside the waypipe app env already enumerates it).
4. If gamescope works: stream to the Mac via waypipe-darwin client →
   cocoa-way; compare fps/CPU vs the llvmpipe path (currently ~17 fps
   capped, 687k frames).

## Risks / unknowns

- gamescope may require presentation versions/features beyond a v1
  subset (e.g., wp_presentation_feedback sync fields); iterate on the
  exact gamescope error output.
- The presented-event timing source: commits vs client presentation -
  wrong timestamps mostly affect gamescope's frame pacing, not its
  backend acceptance.
- waypipe's request dispatch is a giant (interface, opcode) match;
  new opcodes must be wired in the right match arms (the generated
  code provides parse/write helpers).

## Architecture insight (2026-12-24, after baseline build) — REVISES THE PLAN

waypipe's global list is **relayed, not synthesized**: the app's
registry sees the advertisements the REAL client-side compositor sends
(OPCODE_WL_REGISTRY_GLOBAL relay handler, tracking.rs ~4238, with
write_evt_wl_registry_global at ~4374; bind handling ~4418
special-cases linux-dmabuf only). In the demo topology the real
compositor is cocoa-way (Mac) — and neither cocoa-way/Smithay nor
waypipe advertises wp_presentation. That is the true root cause of
gamescope's rejection; a waypipe-only "advertisement patch" is not
where the missing global originates.

Three options, in order of preference:

- **(a) Patch cocoa-way** (Smithay-based, GPL-3.0, Rust): implement
  the wp_presentation global (clock_id/started events + feedback
  objects + presented on frame commit). The correct fix - real
  timestamps, benefits every app; moderate Rust effort in the
  compositor.
- **(b) Patch waypipe server to synthesize** a wp_presentation global
  for hosted apps (clock/feedback faked from waypipe's own commit
  tracking). Self-contained in the already-building waypipe tree;
  less correct (fake timestamps), but fastest to a gamescope boot.
- **(c) Verification shortcut, no patch at all**: run the client side
  as weston-headless ON the test host (weston implements wp_presentation) and
  verify the gamescope+RTX chain via nvidia-smi (gamescope's internal
  Vulkan uses the NVIDIA ICD - already proven enumerable inside the
  waypipe app env). No Mac window needed for the GPU proof; the
  visible demo can then follow with (a) or (b).

Baseline build status: `/volumes/lenovo/developer/waypipe/target/release/waypipe`
(33 MB, features lz4,zstd,dmabuf,gbmfallback, built 2026-12-24).
Build gotcha fixed in `icd/fixbuild.sh`: the wrap-* crates spawn
`bindgen` from PATH; distrobox non-interactive shells lack
~/.cargo/bin (export it in the build script).

## Option (c) — DEAD (2026-12-24, tested on the test host)

Tested: weston 15.0.2 headless as the real client-side compositor in
the waypipe chain, gamescope (640x480) hosting supertux2 on the server
side. Result: gamescope STILL rejects the chain ("Your Wayland
compositor does NOT support wp_presentation/presentation-time"). Root
cause: **weston does not implement wp_presentation at all**
(`strings /usr/bin/weston | grep -ci presentation` → 0). The earlier
assumption "weston carries presentation-time" was wrong - it is
wlroots-based compositors that do, and weston is not wlroots-based.
No compositor available on the test host (weston 15.0.2, kwin) advertises the
global, so no relay shortcut exists.

Harness note (fixed for the next test): same-machine waypipe
client+server must share ONE socket path - the server's `--socket`
points at the client's listening socket (`/tmp/wp-gs-local.sock`);
the ssh -R remote-socket pattern is only for cross-machine tunnels
(the first test died with ENOENT on a nonexistent remote socket).

## Consequence — option (b) is the way (waypipe server synthesis)

waypipe's generated protocol layer ALREADY knows wp_presentation
completely (`src/wayland_gen.rs`: interface name at :2870, opcodes for
destroy/feedback requests, clock_id/presented events, WP_PRESENTATION
name constant; mainloop.rs already tracks `presentation_clock`). The
relay machinery exists; what is missing is a compositor advertising
the global. Patching waypipe's server to synthesize the global for
hosted apps is therefore the fastest route to a booting gamescope:

1. Inject a `write_evt_wl_registry_global(..., WP_PRESENTATION, ver)`
   advertisement into the app's registry stream (server side).
2. On bind: create the object, emit `clock_id` (CLOCK_MONOTONIC) +
   `started`.
3. Handle the feedback request (surface + new_id): create feedback
   objects; emit `presented` with CLOCK_MONOTONIC timestamps when
   frames commit (waypipe already sees commit timing).
4. Version: satisfy gamescope's bound version (iterate on its error
   output; v1 subset likely sufficient for backend acceptance).

Build environment is warm (13 s incremental rebuilds in the distrobox
container). Option (a) (cocoa-way/Smithay implementation with real
client-side timestamps) remains the correct long-term fix but is
larger in scope.
