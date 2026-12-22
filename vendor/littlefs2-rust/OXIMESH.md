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

## Size, again

8. **A sorted-Vec map instead of BTreeMap** (2026-12-12): `src/small_map.rs`
   (`SmallMap`, imported as `BTreeMap` in fs.rs, writer.rs and metadata.rs)
   keeps the entries sorted in a `Vec`, with the part of BTreeMap's API the
   crate uses and the same semantics (key order, `insert` keeps the stored
   key, later entries win in `extend`/`collect`). The maps hold one pair's
   records or one directory's names, where a vector is as fast, and the
   seven BTreeMap instantiations were about 16 KB of flash: the X1 with
   every feature went from 3,324 B over to 11,644 B free.
   - Checked: vendor tests (plus one comparing it with BTreeMap
     operation by operation), the long run (3 seeds x 20,000 saves, 490 s),
     and by hand three real V3 images (`phantump-…/spiffs.bin`,
     `spiffs-after-oximesh.bin`, `xerneas-…/spiffs.bin`): mounted, every
     file listed with its checksum, then a new file, a rewrite, a removal
     and 20 rewrites, remounted and listed again; old and new output
     identical.
   - Heap of a 230-byte save on those images: 26,272 -> 26,112 B and
     23,050 -> 22,890 B (host, counting allocator).

## Fixes, again

9. **Move repair kept the orphan count** (2026-12-20, review H-18): the
   mount-time move repair (global_state.rs) cleared the whole global
   state, so after a power cut with a pending move and an orphaned
   directory pair the orphan was never dropped. It now clears only the
   move, as C's `lfs_fs_demove`. Test:
   `mount_repairs_a_move_and_keeps_the_orphan_to_drop`.

10. **Splits with pair-wide tags** (2026-12-20, review C-05): a split
    read every commit entry as a file, so a MOVESTATE or SOFTTAIL in the
    triggering commit failed it with Corrupt: a rename into a full
    directory on 128-byte blocks (the Wio's geometry, second rename) and
    a mkdir that splits its parent. And a mkdir that split its parent
    left the new directory off the metadata thread, where C littlefs'
    traverse would treat its blocks as free. Splits now skip id-0x3ff
    tags, mkdir always threads the new pair, and the split tail takes
    that softtail (layout.rs, dir_ops.rs). Tests:
    `small_blocks_mkdir_splits_keep_every_directory_threaded`,
    `small_blocks_cross_directory_renames_split_the_destination`.

11. **`as_filesystem` borrows** (2026-12-20, review C-04): it returned
    `&Filesystem<'static>`, which safe code could clone and keep after
    the `FilesystemMut` (and its device) was dropped. It now returns a
    view tied to the borrow. The internal `'static` view itself stays.

12. **Appends copy the partial tail block** (2026-12-20, review H-19): an
    append re-programmed the file's last block in place (from offset 0,
    old bytes as 0xff), past the nRF52 NVMC's two writes per word and
    before the metadata commit. It now copies the partial block to a
    fresh one, as C's `lfs_ctz_extend`; the file's own blocks are never
    written again. Test: `appends_leave_the_file_blocks_untouched`.

13. **Format programs only the commit** (2026-12-21): format programmed
    the whole first block, its 0xff tail too, and the first mkdir then
    wrote those words again (two writes, the nRF52's limit). Format now
    programs only the commit, as C's `lfs_format`; over 2,000 saves every
    word is written once per erase. Test:
    `saves_write_each_flash_word_once_per_erase`.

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

The crate still allocates on every operation (map/Vec per call, a
block-sized Vec per read; measured 4.7–16 KB peaks on the V3 geometry,
1–2.3 KB on the Wio's, up to ~550 allocations per write).
