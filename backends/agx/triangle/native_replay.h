/* dxdirect-native replay of the captured AGX add-compute (no Metal).
 *
 * Executes the applegpu-captured op sequence (native_ops_data, generated
 * from m6_add.cap — a live Metal add-compute on this M6/macOS 27.3 box)
 * through dxdirect's own IOKit code path on a FRESH user-client connection:
 *
 *   - sel-0x09 ResourceCreate calls with the captured 104B structs; after
 *     each, the live OUT's gpu_va/gpu_va2 are learned into a VA map
 *     (captured -> live). Rids are deterministic per fresh connection
 *     (verified empirically), so handle references need no patching.
 *   - resource contents restored from the capture with every u64 remapped
 *     through the learned map (the Python replay's patch_u64_buf, ported).
 *   - queue setup (0x07/0x10/0x1c) and shmem (0x0e) as captured; the queue
 *     id from the 0x07 OUT feeds the trap's p1.
 *   - the trap0 submit in the decoded native format: 64B snap
 *     {record_type, submit_flags, reserved=0, cb0, cb1} + p4 = snap+0x84,
 *     descriptors zeroed (the replay experiments proved every descriptor
 *     field is decorative — all five zeroed individually still PASS).
 *   - the expected output (captured 16B) polled at its remapped address.
 *
 * Returns 0 on PASS (output matches within timeout), 1 otherwise. */

#ifndef NATIVE_REPLAY_H
#define NATIVE_REPLAY_H

#include <stdbool.h>
#include <stddef.h>

bool native_replay_add(const char *service_name, size_t timeout_ms);

#endif /* NATIVE_REPLAY_H */