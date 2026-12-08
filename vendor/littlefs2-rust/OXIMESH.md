# littlefs2-rust, vendored for OxiMesh

Upstream: littlefs2-rust 0.1.1 (MIT, https://github.com/duanjr/littlefs-rust),
committed unmodified first; every change since is marked `OxiMesh:` in the
source. Found by stress-testing our save pattern (stream to `.tmp`, rename
over the old file) on both board geometries.

## Fixes

1. **Full metadata block → NoSpace instead of compaction.** Several commit
   paths appended to the active block with a bare `?`. C littlefs compacts
   the pair into its other block when the log is full. Now
   `program_pair_update` (commit.rs) appends or compacts. Before: the V3
   geometry (384 × 4 KiB) failed at save #857, the Wio's (224 × 128 B) at
   the third rewrite of one file.
2. **Impossible split.** On 128-byte blocks the split heuristic fires on
   every create, leaving pairs with dead log entries and no live files; a
   create there could neither append nor split (< 2 records). It now
   compacts instead (layout.rs).
3. **Move markers written as absolute state, not per-pair delta.** On mount
   each pair's last MOVESTATE is XORed with all others. Three rename paths
   (dir_ops.rs) and the mount-time move repair (global_state.rs) wrote the
   raw desired state, so stale copies piled up across pairs and cancelled
   out; a relocation mid-rename then found the file referenced twice and
   failed with Corrupt (Wio geometry, save #1089). Now they write
   `global_state_replacement_for_pair`, as C's lfs_dir_commit does.
4. **Pending move counted as corruption.** While a move is pending the file
   is legitimately referenced from two pairs; the allocator rebuild now
   allows that (api.rs), as C's traverse only sets bits.

## Size

5. **Unstable sorts where the key is unique** (2026-12-02): directory
   names in `walk_dir_with` (read.rs) and file ids within one pair
   (commit.rs, layout.rs) use `sort_unstable_*`. Same order, since no two
   keys are equal; about 4–5 KB less flash on the nRF52 images. The two
   name sorts in layout.rs that merge a pair's files with new entries stay
   stable: equal names cannot be ruled out there.
6. **No library stable sort** (2026-12-03): those two name sorts are a
   small stable insertion sort (`sort_by_name_stable`, layout.rs; same
   order, equal names keep theirs), and a file record's attributes are
   inserted into their BTreeMap one by one instead of `collect()`ed, which
   sorted its already ordered input (metadata.rs). About 5 KB less flash.

## Heap

7. **Less heap per save** (2026-12-03): on 4 KiB blocks a save of a
   230-byte file briefly needed up to 28 KiB of heap (measured on a Heltec
   V3's image), which panicked an ESP32 without PSRAM.
   - `MetadataPair::read_from` (metadata.rs) reads both revision words first
     and parses only the newer side whole, the older one only when the newer
     holds no valid commit: the same choice as before, one block buffer
     instead of two.
   - The allocator rebuild (`mark_pair_tree_from_device`, api.rs) no longer
     clones the head pair and drops each child directory's pair before
     descending, in the same order.
   - Result on that image: the worst save 28.2 -> 22.0 KiB, config.proto
     26.6 -> 20.7 KiB. The stress tests and the long run (3 seeds x 20,000
     saves) pass. What is left at the peak is mostly pairs in real use and
     `parse`'s `shrink_to_fit` copy (keeping whole blocks would cost more).

## Tests (src/fs/mutable/tests.rs)

- `small_blocks_rewrite_the_same_file_many_times`
- `wio_geometry_survives_the_save_pattern` (2,000 saves),
  `esp32_geometry_survives_the_save_pattern` (1,000 saves): every round
  checks all file contents, block ownership and a zero global state;
  remount every 25 saves.
- `long_wio_save_pattern_three_seeds` (`--ignored`): 3 seeds × 20,000
  saves on both geometries, about 13 minutes.

Also checked by hand: the C++ V3 image (`oximesh-golden/xerneas-…/spiffs.bin`)
mounts, all 13 files match the C extraction byte for byte, also after 50
rewrites and a remount.

## Not done yet

The crate still allocates on every operation (BTreeMap/Vec per call, a
block-sized Vec per read; measured 4.7–16 KB peaks on the V3 geometry,
1–2.3 KB on the Wio's, up to ~550 allocations per write).
