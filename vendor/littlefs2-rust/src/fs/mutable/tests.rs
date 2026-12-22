#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryBlockDevice;

    #[derive(Clone)]
    struct RecordingBlockDevice {
        inner: MemoryBlockDevice,
        snapshots: Vec<Vec<u8>>,
    }

    impl RecordingBlockDevice {
        fn new(cfg: Config) -> Self {
            Self {
                inner: MemoryBlockDevice::new_erased(cfg).expect("memory device"),
                snapshots: Vec::new(),
            }
        }

        fn clear_snapshots(&mut self) {
            self.snapshots.clear();
        }

        fn record(&mut self) {
            self.snapshots.push(self.inner.as_bytes().to_vec());
        }
    }

    impl BlockDevice for RecordingBlockDevice {
        fn config(&self) -> Config {
            self.inner.config()
        }

        fn read(&self, block: u32, off: usize, out: &mut [u8]) -> Result<()> {
            self.inner.read(block, off, out)
        }

        fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> Result<()> {
            self.inner.prog(block, off, data)?;
            self.record();
            Ok(())
        }

        fn erase(&mut self, block: u32) -> Result<()> {
            self.inner.erase(block)?;
            self.record();
            Ok(())
        }

        fn sync(&mut self) -> Result<()> {
            self.inner.sync()
        }
    }

    fn append_movestate(image: &mut [u8], cfg: Config, pair: &MetadataPair, delta: GlobalState) {
        let start = pair.active_block as usize * cfg.block_size;
        let end = start + cfg.block_size;
        let block = image.get_mut(start..end).expect("metadata block slice");
        let mut payload = Vec::new();
        payload.extend_from_slice(&delta.tag.to_le_bytes());
        payload.extend_from_slice(&delta.pair[0].to_le_bytes());
        payload.extend_from_slice(&delta.pair[1].to_le_bytes());
        let entry = CommitEntry::new(Tag::new(LFS_TYPE_MOVESTATE, 0x3ff, 12), &payload);
        let mut writer =
            MetadataCommitWriter::append(block, 16, pair.state).expect("append movestate commit");
        writer
            .write_entries(&[entry])
            .expect("write movestate entry");
        writer.finish().expect("finish movestate commit");
    }

    #[test]
    fn mutable_mount_clears_orphan_only_global_state() {
        let cfg = Config {
            block_size: 512,
            block_count: 32,
        };
        let mut builder = ImageBuilder::new(cfg).expect("builder");
        builder
            .add_inline_file("/keep.txt", b"still visible")
            .expect("create visible file");
        let mut image = builder.build().expect("build image");
        let fs = Filesystem::mount(&image, cfg).expect("mount image before orphan marker");
        let root = fs.root.clone();
        append_movestate(
            &mut image,
            cfg,
            &root,
            GlobalState {
                tag: 0x8000_0000,
                pair: [0, 0],
            },
        );
        let marked = Filesystem::mount(&image, cfg).expect("mount image with orphan marker");
        assert!(marked.global_state().has_orphans());

        let device = MemoryBlockDevice::from_bytes(cfg, &image).expect("device from image");
        let mounted = Filesystem::mount_device_mut(device).expect("mutable mount repairs marker");
        assert_eq!(
            mounted.as_filesystem().global_state(),
            GlobalState::default()
        );
        assert_eq!(
            mounted
                .read_file("/keep.txt")
                .expect("visible file survives"),
            b"still visible"
        );
    }

    #[test]
    fn cross_parent_rename_records_and_clears_move_state() {
        let cfg = Config {
            block_size: 512,
            block_count: 64,
        };
        let mut device = RecordingBlockDevice::new(cfg);
        Filesystem::format_device(&mut device).expect("format device");
        {
            let mut mounted = Filesystem::mount_device_mut(device).expect("mount device");
            mounted.create_dir("/a").expect("create source parent");
            mounted.create_dir("/b").expect("create destination parent");
            mounted
                .create_file("/a/file.txt", b"payload")
                .expect("create source file");
            device = mounted.into_device();
        }

        let before = Filesystem::mount_device(&device.inner).expect("mount before rename");
        let source_parent = before.resolve_dir("/a").expect("resolve source parent");
        let source = before
            .files_in_pair_chain(&source_parent)
            .expect("source entries")
            .into_iter()
            .find(|file| file.name == "file.txt")
            .expect("source file");
        let move_state = GlobalState {
            tag: Tag::new(LFS_TYPE_DELETE, source.id, 0).0,
            pair: source_parent.pair,
        };
        device.clear_snapshots();

        let mut mounted = Filesystem::mount_device_mut(device).expect("remount device");
        mounted
            .rename_file("/a/file.txt", "/b/file.txt")
            .expect("cross-parent rename");
        let device = mounted.into_device();

        assert!(
            device.snapshots.iter().any(|snapshot| {
                Filesystem::mount(snapshot, cfg)
                    .map(|fs| fs.global_state() == move_state)
                    .unwrap_or(false)
            }),
            "destination commit should expose a pending move state before source delete clears it"
        );
        let final_fs = Filesystem::mount_device(&device.inner).expect("mount final image");
        assert_eq!(final_fs.global_state(), GlobalState::default());
        assert_eq!(
            final_fs.read_file("/b/file.txt").expect("renamed payload"),
            b"payload"
        );
        assert!(matches!(
            final_fs.read_file("/a/file.txt"),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn mutable_mount_repairs_half_orphan_after_root_child_relocation() {
        let cfg = Config {
            block_size: 512,
            block_count: 64,
        };
        let mut device = RecordingBlockDevice::new(cfg);
        Filesystem::format_device(&mut device).expect("format device");
        {
            let mut mounted = Filesystem::mount_device_mut(device).expect("mount device");
            mounted.create_dir("/docs").expect("create child directory");
            mounted
                .create_file("/docs/note.txt", b"old")
                .expect("create file before relocation");
            device = mounted.into_device();
        }
        let (half_orphan, relocated) = {
            let mut device = device;
            let mut found = None;
            for attempt in 0..128 {
                device.clear_snapshots();
                let mut mounted = Filesystem::mount_device_mut(device)
                    .expect("remount before relocation attempt");
                mounted.set_block_cycles(Some(1));
                let data = format!("relocated-{attempt:02}").into_bytes();
                mounted
                    .write_file("/docs/note.txt", &data)
                    .expect("root child pair relocation attempt");
                device = mounted.into_device();

                // With C's exact `block_cycles` cadence, `block_cycles = 1`
                // relocates only when `(rev + 1) % 3 == 0`. Earlier attempts
                // are still real metadata writes that may append or compact,
                // so the test loops until it sees the half-orphan parent
                // update snapshot that only relocation can produce.
                if let Some(snapshot) = device.snapshots.iter().find(|snapshot| {
                    Filesystem::mount(snapshot, cfg)
                        .map(|fs| {
                            fs.global_state().has_orphans()
                                && fs.read_file("/docs/note.txt").is_ok_and(|read| read == data)
                        })
                        .unwrap_or(false)
                }) {
                    found = Some((snapshot.clone(), data));
                    break;
                }
            }
            found.expect("parent update snapshot should expose a pending half-orphan")
        };

        let repair_device =
            MemoryBlockDevice::from_bytes(cfg, &half_orphan).expect("half-orphan snapshot device");
        let repaired =
            Filesystem::mount_device_mut(repair_device).expect("mutable mount repairs half-orphan");
        assert_eq!(
            repaired.as_filesystem().global_state(),
            GlobalState::default(),
            "half-orphan repair should clear the orphan count"
        );
        assert_eq!(
            repaired
                .read_file("/docs/note.txt")
                .expect("relocated file remains visible after repair"),
            relocated
        );

        let docs = repaired
            .as_filesystem()
            .resolve_dir("/docs")
            .expect("resolve relocated child directory");
        let predecessor = repaired
            .predecessor_in_thread(docs.pair)
            .expect("scan metadata thread")
            .expect("relocated child directory stays threaded");
        let tail = predecessor
            .tail()
            .expect("read predecessor tail")
            .expect("predecessor has a tail");
        assert!(
            !tail.split && FilesystemMut::<MemoryBlockDevice>::pair_is_sync(tail.pair, docs.pair),
            "repair should retarget the softtail to the relocated pair"
        );
    }

    /// OxiMesh: a power cut can leave a pending move and an orphaned
    /// directory pair together. Clearing the move kept the orphan count
    /// zeroed, so the orphan stayed threaded for good (review H-18).
    #[test]
    fn mount_repairs_a_move_and_keeps_the_orphan_to_drop() {
        let cfg = Config {
            block_size: 512,
            block_count: 64,
        };
        let mut device = MemoryBlockDevice::new_erased(cfg).expect("device");
        Filesystem::format_device(&mut device).expect("format device");
        let mut mounted = Filesystem::mount_device_mut(device).expect("mount device");
        // Root ids follow the names (the superblock is id 0), so zdir comes
        // last and deleting it shifts no other id.
        mounted.create_file("/keep.txt", b"keep").expect("keep");
        mounted.create_file("/moved.txt", b"moved").expect("moved");
        mounted.create_dir("/zdir").expect("zdir");
        let mut image = mounted.into_device().as_bytes().to_vec();

        let fs = Filesystem::mount(&image, cfg).expect("mount before crash");
        let root = fs.root.clone();
        let orphan = fs.resolve_dir("/zdir").expect("zdir pair").pair;
        let ids: Vec<(String, u16)> = fs
            .files_in_pair_chain(&root)
            .expect("root entries")
            .into_iter()
            .map(|file| (file.name, file.id))
            .collect();
        let id = |name: &str| ids.iter().find(|(n, _)| n == name).expect("entry").1;
        assert!(id("keep.txt") < id("moved.txt") && id("moved.txt") < id("zdir"));

        // One commit: zdir's DIRSTRUCT deleted (its pair stays threaded),
        // a pending move of moved.txt and one orphan.
        let start = root.active_block as usize * cfg.block_size;
        let block = &mut image[start..start + cfg.block_size];
        let mut payload = Vec::new();
        let state = Tag::new(LFS_TYPE_DELETE, id("moved.txt"), 0).0 | 0x8000_0001;
        payload.extend_from_slice(&state.to_le_bytes());
        payload.extend_from_slice(&root.pair[0].to_le_bytes());
        payload.extend_from_slice(&root.pair[1].to_le_bytes());
        let entries = [
            CommitEntry::new(Tag::new(LFS_TYPE_DELETE, id("zdir"), 0), &[]),
            CommitEntry::new(Tag::new(LFS_TYPE_MOVESTATE, 0x3ff, 12), &payload),
        ];
        let mut writer = MetadataCommitWriter::append(block, 16, root.state).expect("append");
        writer.write_entries(&entries).expect("write entries");
        writer.finish().expect("finish commit");
        let crashed = Filesystem::mount(&image, cfg).expect("mount crashed image");
        assert!(crashed.global_state().has_move() && crashed.global_state().has_orphans());
        assert!(crashed.resolve_dir("/zdir").is_err(), "zdir is unreferenced");

        let device = MemoryBlockDevice::from_bytes(cfg, &image).expect("device from image");
        let repaired = Filesystem::mount_device_mut(device).expect("mutable mount repairs");
        assert_eq!(repaired.as_filesystem().global_state(), GlobalState::default());
        assert_eq!(repaired.read_file("/keep.txt").expect("keep survives"), b"keep");
        assert!(matches!(repaired.read_file("/moved.txt"), Err(Error::NotFound)));
        assert!(
            repaired.predecessor_in_thread(orphan).expect("thread scan").is_none(),
            "the orphaned pair should be dropped from the thread"
        );
    }

    #[test]
    fn block_cycles_one_uses_c_odd_modulus_before_relocating() {
        let cfg = Config {
            block_size: 512,
            block_count: 64,
        };
        let mut device = RecordingBlockDevice::new(cfg);
        Filesystem::format_device(&mut device).expect("format device");
        let mut mounted = Filesystem::mount_device_mut(device).expect("mount device");
        mounted.create_dir("/docs").expect("create child directory");
        mounted
            .create_file("/docs/note.txt", b"old")
            .expect("create file before relocation check");
        let before = mounted
            .as_filesystem()
            .resolve_dir("/docs")
            .expect("resolve child before block-cycle write")
            .pair;

        mounted.set_block_cycles(Some(1));
        mounted
            .write_file("/docs/note.txt", b"first update")
            .expect("first update should stay in place");
        let after = mounted
            .as_filesystem()
            .resolve_dir("/docs")
            .expect("resolve child after block-cycle write")
            .pair;

        // In upstream C, block_cycles=1 maps to an odd interval of 3, so a
        // freshly created child pair at rev=1 must not relocate on the next
        // write. A simple `rev >= block_cycles` policy would move here and
        // would fail this test by changing the DIRSTRUCT pair.
        assert_eq!(after, before);
    }

    /// OxiMesh: the Wio's geometry (128-byte blocks, 224 of them). Rewriting a
    /// small file in a directory beside a few others failed with NoSpace from
    /// the third rewrite on, with 22 of 224 blocks used.
    #[test]
    fn small_blocks_rewrite_the_same_file_many_times() {
        let cfg = Config { block_size: 128, block_count: 224 };
        let mut device = MemoryBlockDevice::new_erased(cfg).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        fs.create_dir("/prefs").expect("dir");
        let data = [0x5Au8; 300];
        for i in 0..4 {
            fs.write_file(&alloc::format!("/prefs/f{i}.proto"), &data).expect("create");
        }
        for pass in 0..40u8 {
            let mut changed = data;
            changed[0] = pass;
            fs.write_file("/prefs/f0.proto", &changed)
                .unwrap_or_else(|e| panic!("rewrite {pass}: {e:?}"));
            assert_eq!(fs.read_file("/prefs/f0.proto").expect("read"), changed);
        }
        let mounted = Filesystem::mount_device_mut(fs.into_device()).expect("remount");
        assert_eq!(mounted.read_file("/prefs/f3.proto").expect("read"), data);
    }

    /// Every directory's pair (and its split tails) is on the metadata
    /// thread, as C littlefs' traverse needs.
    fn assert_dirs_threaded(fs: &FilesystemMut<MemoryBlockDevice>, dirs: &[String]) {
        let (_, threaded) = fs.threaded_global_state().expect("thread walk");
        for dir in dirs {
            let head = fs.as_filesystem().resolve_dir(dir).expect("resolve dir");
            for pair in fs.metadata_pair_chain(&head).expect("dir chain") {
                assert!(
                    threaded.iter().any(|p| FilesystemMut::<MemoryBlockDevice>::pair_is_sync(*p, pair.pair)),
                    "{dir}: pair {:?} is not on the metadata thread",
                    pair.pair
                );
            }
        }
    }

    /// OxiMesh: on 128-byte blocks a mkdir that splits its parent failed
    /// with Corrupt (its softtail counted as a file), and a split create
    /// left the new directory off the thread (review C-05).
    #[test]
    fn small_blocks_mkdir_splits_keep_every_directory_threaded() {
        let cfg = Config { block_size: 128, block_count: 224 };
        let mut device = MemoryBlockDevice::new_erased(cfg).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        fs.create_dir("/prefs").expect("prefs");
        for i in 0..6 {
            fs.write_file(&alloc::format!("/prefs/f{i}.proto"), &[i as u8; 40]).expect("file");
        }
        let mut dirs = vec![String::from("/prefs")];
        for i in 0..8 {
            let root_dir = alloc::format!("/d{i}");
            fs.create_dir(&root_dir).unwrap_or_else(|e| panic!("mkdir {root_dir}: {e:?}"));
            dirs.push(root_dir);
            let child = alloc::format!("/prefs/s{i}");
            fs.create_dir(&child).unwrap_or_else(|e| panic!("mkdir {child}: {e:?}"));
            dirs.push(child);
            assert_dirs_threaded(&fs, &dirs);
        }
        let fs = Filesystem::mount_device_mut(fs.into_device()).expect("remount");
        assert_dirs_threaded(&fs, &dirs);
        assert!(fs.as_filesystem().global_state().is_zero());
        for i in 0..6 {
            assert_eq!(
                fs.read_file(&alloc::format!("/prefs/f{i}.proto")).expect("read"),
                [i as u8; 40]
            );
        }
    }

    /// OxiMesh: a rename into a full directory on 128-byte blocks splits it
    /// with the move marker in the same commit, which failed with Corrupt
    /// (review C-05).
    #[test]
    fn small_blocks_cross_directory_renames_split_the_destination() {
        let cfg = Config { block_size: 128, block_count: 224 };
        let mut device = MemoryBlockDevice::new_erased(cfg).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        fs.create_dir("/a").expect("a");
        fs.create_dir("/b").expect("b");
        for i in 0..10u8 {
            fs.write_file(&alloc::format!("/a/f{i}"), &[i; 30]).expect("file");
        }
        for i in 0..10u8 {
            fs.rename_file(&alloc::format!("/a/f{i}"), &alloc::format!("/b/f{i}"))
                .unwrap_or_else(|e| panic!("rename f{i}: {e:?}"));
            assert!(fs.as_filesystem().global_state().is_zero(), "move left pending");
        }
        let fs = Filesystem::mount_device_mut(fs.into_device()).expect("remount");
        assert_dirs_threaded(&fs, &[String::from("/a"), String::from("/b")]);
        for i in 0..10u8 {
            assert_eq!(fs.read_file(&alloc::format!("/b/f{i}")).expect("read"), [i; 30]);
            assert!(matches!(fs.read_file(&alloc::format!("/a/f{i}")), Err(Error::NotFound)));
        }
    }

    /// A device that refuses to program the blocks a file already owns.
    struct FrozenBlocks {
        inner: MemoryBlockDevice,
        frozen: Vec<u32>,
    }

    impl BlockDevice for FrozenBlocks {
        fn config(&self) -> Config {
            self.inner.config()
        }

        fn read(&self, block: u32, off: usize, out: &mut [u8]) -> Result<()> {
            self.inner.read(block, off, out)
        }

        fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> Result<()> {
            assert!(!self.frozen.contains(&block), "file block {block} programmed again");
            self.inner.prog(block, off, data)
        }

        fn erase(&mut self, block: u32) -> Result<()> {
            assert!(!self.frozen.contains(&block), "file block {block} erased");
            self.inner.erase(block)
        }

        fn sync(&mut self) -> Result<()> {
            self.inner.sync()
        }
    }

    /// OxiMesh: an append programmed the file's partial last block again in
    /// place (XModem's 128-byte chunks on the nRF52, whose NVMC allows two
    /// writes per word between erases); it now copies it to a fresh block,
    /// as C's lfs_ctz_extend, and leaves the file's blocks alone (review
    /// H-19).
    #[test]
    fn appends_leave_the_file_blocks_untouched() {
        let cfg = Config { block_size: 128, block_count: 224 };
        let device = FrozenBlocks {
            inner: MemoryBlockDevice::new_erased(cfg).expect("device"),
            frozen: Vec::new(),
        };
        let mut device = device;
        Filesystem::format_device(&mut device).expect("format");
        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        let mut expected = vec![0x11u8; 300];
        fs.write_file("/data.bin", &expected).expect("create");
        for round in 0..12u8 {
            let (_, file) = fs.find_record_in_pair_chain(&fs.fs.root.clone(), "data.bin").expect("record");
            let FileData::Ctz { head, size } = file.data else { panic!("not a CTZ file") };
            fs.device.frozen = fs.ctz_blocks_from_device(head, size).expect("blocks");
            let chunk = vec![round; 40 + round as usize * 7];
            fs.append_file("/data.bin", &chunk)
                .unwrap_or_else(|e| panic!("append {round}: {e:?}"));
            fs.device.frozen.clear();
            expected.extend_from_slice(&chunk);
            assert_eq!(fs.read_file("/data.bin").expect("read"), expected);
        }
        let fs = Filesystem::mount_device_mut(fs.into_device()).expect("remount");
        assert_eq!(fs.read_file("/data.bin").expect("read"), expected);
    }

    /// OxiMesh: the firmware's save pattern on both board geometries. Each
    /// round streams a file to `.tmp` in 256-byte parts and renames it over
    /// the old one; contents are checked every round and after remounts.
    fn stress_save_pattern(cfg: Config, sizes: &[usize], rounds: u32, seed: u32) {
        let mut device = MemoryBlockDevice::new_erased(cfg).expect("device");
        Filesystem::format_device(&mut device).expect("format");
        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        fs.create_dir("/prefs").expect("dir");
        let content = |file: usize, round: u32| -> Vec<u8> {
            let len = sizes[file] - (round as usize * 7 + file * 13) % (sizes[file] / 4 + 1);
            (0..len).map(|i| (i as u32 ^ round.wrapping_mul(31) ^ file as u32 * 97) as u8).collect()
        };
        let mut current: Vec<Vec<u8>> = Vec::new();
        for (file, _) in sizes.iter().enumerate() {
            let data = content(file, 0);
            fs.write_file(&alloc::format!("/prefs/f{file}"), &data).expect("create");
            current.push(data);
        }
        let mut seed = seed;
        for round in 1..=rounds {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let file = seed as usize % sizes.len();
            let data = content(file, round);
            let path = alloc::format!("/prefs/f{file}");
            let tmp = alloc::format!("/prefs/f{file}.tmp");
            let mut writer = fs
                .create_file_writer(&tmp)
                .unwrap_or_else(|e| panic!("round {round} open f{file}: {e:?}"));
            for part in data.chunks(256) {
                writer.write_all(part).unwrap_or_else(|e| panic!("round {round} write f{file}: {e:?}"));
            }
            writer.close().unwrap_or_else(|e| panic!("round {round} close f{file}: {e:?}"));
            fs.rename_file(&tmp, &path)
                .unwrap_or_else(|e| panic!("round {round} rename f{file}: {e:?}"));
            current[file] = data;
            assert!(
                fs.fs.global_state().is_zero(),
                "round {round}: global state left {:?}",
                fs.fs.global_state()
            );
            fs.used_blocks().unwrap_or_else(|e| panic!("round {round}: used blocks {e:?}"));
            if round % 25 == 0 {
                fs = Filesystem::mount_device_mut(fs.into_device()).expect("remount");
            }
            for (other, expected) in current.iter().enumerate() {
                let got = fs.read_file(&alloc::format!("/prefs/f{other}")).expect("read");
                assert!(&got == expected, "round {round}: f{other} differs");
            }
        }
    }

    #[test]
    fn wio_geometry_survives_the_save_pattern() {
        // nRF52 InternalFS: 128-byte blocks over 28 KiB, the C++ /prefs set.
        stress_save_pattern(
            Config { block_size: 128, block_count: 224 },
            &[350, 420, 180, 60, 90, 1157, 3200],
            2000,
            0x1234_5678,
        );
    }

    #[test]
    fn esp32_geometry_survives_the_save_pattern() {
        stress_save_pattern(
            // ESP32-S3 V3: 1.5 MiB of 4 KiB blocks.
            Config { block_size: 4096, block_count: 384 },
            &[350, 420, 180, 60, 90, 1157, 12_000, 30_000],
            1000,
            0x1234_5678,
        );
    }

    /// Long run, by hand: `cargo test --release -- --ignored long_`.
    #[test]
    #[ignore]
    fn long_wio_save_pattern_three_seeds() {
        for seed in [0x1234_5678, 0xDEAD_BEEF, 0x0BAD_F00D] {
            stress_save_pattern(
                Config { block_size: 128, block_count: 224 },
                &[350, 420, 180, 60, 90, 1157, 3200],
                20_000,
                seed,
            );
            stress_save_pattern(
                Config { block_size: 4096, block_count: 384 },
                &[350, 420, 180, 60, 90, 1157, 12_000, 30_000],
                20_000,
                seed,
            );
        }
    }

    /// A device that writes whole 32-bit words, as the nRF52 driver does,
    /// and refuses a second write to any word before its block is erased.
    struct WordsOnce {
        inner: MemoryBlockDevice,
        written: Vec<bool>,
    }

    impl BlockDevice for WordsOnce {
        fn config(&self) -> Config {
            self.inner.config()
        }

        fn read(&self, block: u32, off: usize, out: &mut [u8]) -> Result<()> {
            self.inner.read(block, off, out)
        }

        fn prog(&mut self, block: u32, off: usize, data: &[u8]) -> Result<()> {
            let start = block as usize * self.inner.config().block_size + off;
            for word in start / 4..(start + data.len()).div_ceil(4) {
                assert!(!self.written[word], "block {block} word {} written twice", word % 32);
                self.written[word] = true;
            }
            self.inner.prog(block, off, data)
        }

        fn erase(&mut self, block: u32) -> Result<()> {
            let words = self.inner.config().block_size / 4;
            self.written[block as usize * words..(block as usize + 1) * words].fill(false);
            self.inner.erase(block)
        }
    }

    /// OxiMesh: format programmed the whole first block, its erased tail
    /// too, and the first mkdir then wrote those words again. The nRF52's
    /// NVMC counts every word write between erases (two at most), so every
    /// word is now written once, as with C littlefs.
    #[test]
    fn saves_write_each_flash_word_once_per_erase() {
        let cfg = Config { block_size: 128, block_count: 224 };
        let device = WordsOnce {
            inner: MemoryBlockDevice::new_erased(cfg).expect("device"),
            written: vec![false; cfg.block_size * cfg.block_count / 4],
        };
        let mut device = device;
        Filesystem::format_device(&mut device).expect("format");
        let mut fs = Filesystem::mount_device_mut(device).expect("mount");
        fs.create_dir("/prefs").expect("dir");
        let sizes = [350usize, 60, 1157, 3200];
        for round in 0..200u32 {
            let file = round as usize % sizes.len();
            let data: Vec<u8> = (0..sizes[file] - round as usize % 17).map(|i| (i as u32 ^ round) as u8).collect();
            let tmp = alloc::format!("/prefs/f{file}.tmp");
            let mut writer = fs.create_file_writer(&tmp).expect("open");
            for part in data.chunks(256) {
                writer.write_all(part).expect("write");
            }
            writer.close().expect("close");
            fs.rename_file(&tmp, &alloc::format!("/prefs/f{file}")).expect("rename");
            if round % 50 == 49 {
                fs = Filesystem::mount_device_mut(fs.into_device()).expect("remount");
            }
            assert_eq!(fs.read_file(&alloc::format!("/prefs/f{file}")).expect("read"), data);
        }
    }
}
