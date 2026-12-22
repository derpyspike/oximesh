// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
// Builds a synthetic littlefs v1.7 image like the Adafruit nRF52 InternalFS
// (4 KiB blocks, 7 blocks) and prints each file's path, size and CRC-32.
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include "lfs.h"

#define BLOCK 128
#define COUNT 224
static uint8_t flash[BLOCK * COUNT];

static int rd(const struct lfs_config *c, lfs_block_t b, lfs_off_t o, void *buf, lfs_size_t n) { memcpy(buf, flash + b * BLOCK + o, n); return 0; }
static int pr(const struct lfs_config *c, lfs_block_t b, lfs_off_t o, const void *buf, lfs_size_t n) { memcpy(flash + b * BLOCK + o, buf, n); return 0; }
static int er(const struct lfs_config *c, lfs_block_t b) { memset(flash + b * BLOCK, 0xff, BLOCK); return 0; }
static int sy(const struct lfs_config *c) { return 0; }

static uint32_t crc32(const uint8_t *d, size_t n) { uint32_t c = 0xffffffff; for (size_t i = 0; i < n; i++) { c ^= d[i]; for (int k = 0; k < 8; k++) c = (c >> 1) ^ (0xedb88320 & -(c & 1)); } return ~c; }

static void put(lfs_t *fs, const char *path, size_t len, uint8_t seed) {
    uint8_t *data = malloc(len);
    for (size_t i = 0; i < len; i++) data[i] = (uint8_t)(i * 31 + seed);
    lfs_file_t f;
    if (lfs_file_open(fs, &f, path, LFS_O_WRONLY | LFS_O_CREAT | LFS_O_TRUNC)) { printf("open %s failed\n", path); exit(1); }
    lfs_file_write(fs, &f, data, len);
    lfs_file_close(fs, &f);
    free(data);
}

static void list(lfs_t *fs, const char *dir) {
    lfs_dir_t d; struct lfs_info info;
    lfs_dir_open(fs, &d, dir);
    while (lfs_dir_read(fs, &d, &info) > 0) {
        if (!strcmp(info.name, ".") || !strcmp(info.name, "..")) continue;
        char path[64]; snprintf(path, sizeof path, "%s%s%s", dir, strcmp(dir, "/") ? "/" : "", info.name);
        if (info.type == LFS_TYPE_DIR) { list(fs, path); continue; }
        uint8_t *buf = malloc(info.size); lfs_file_t f;
        lfs_file_open(fs, &f, path, LFS_O_RDONLY); lfs_file_read(fs, &f, buf, info.size); lfs_file_close(fs, &f);
        printf("%s %u %08x\n", path, (unsigned)info.size, crc32(buf, info.size));
        free(buf);
    }
    lfs_dir_close(fs, &d);
}

int main(int argc, char **argv) {
    struct lfs_config cfg = { .read = rd, .prog = pr, .erase = er, .sync = sy,
        .read_size = BLOCK, .prog_size = BLOCK, .block_size = BLOCK, .block_count = COUNT, .lookahead = 128 };
    lfs_t fs;
    memset(flash, 0xff, sizeof flash);
    lfs_format(&fs, &cfg);
    lfs_mount(&fs, &cfg);
    lfs_mkdir(&fs, "/prefs");
    put(&fs, "/prefs/config.proto", 226, 1);
    put(&fs, "/prefs/channels.proto", 277, 2);
    put(&fs, "/prefs/nodes.proto", 9000, 3);      // spans three blocks
    put(&fs, "/prefs/device.proto", 124, 4);
    put(&fs, "/prefs/device.proto", 130, 5);      // rewritten
    put(&fs, "/nexus.tmp", 2711, 6);
    lfs_rename(&fs, "/nexus.tmp", "/nexus.bin");  // rename, as C++ writeVault does
    lfs_mkdir(&fs, "/prefs/sub");
    put(&fs, "/prefs/sub/deep.bin", 13, 7);
    list(&fs, "/");
    lfs_unmount(&fs);
    FILE *out = fopen(argv[1], "wb"); fwrite(flash, 1, sizeof flash, out); fclose(out);
    return 0;
}
