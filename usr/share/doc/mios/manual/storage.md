<!-- AI-hint: Manual pages distilled from the source comments of storage, sanitized, each passage anchored to the comment it came from. -->

# storage

### MiOS OCI Container Image Storage LRU Garbage Collection &...

MiOS OCI Container Image Storage LRU Garbage Collection & Deduplication Daemon.

Maintains container graph storage integrity:
1. Podman Graph Inspection: Evaluates image layers, manifests, and active container bindings.
2. LRU Eviction Ordering: Sorts unreferenced dangling images by last access timestamp.
3. Automated Threshold Pruning: Prunes oldest unused images when storage exceeds high watermark (default 85%).
4. Invariant Protection: Bound production and base OS images are pinned and exempt from pruning.

<!-- mios-src:5ff0a26427e8 from usr/libexec/mios/storage/container_gc.py:4-12 -->

### Compares current manifest against baseline manifest to...

Compares current manifest against baseline manifest to determine:
    - New chunks that must be compressed and transmitted.
    - Deduped chunks that already exist on remote target.
    - Deleted files / obsolete chunks.

<!-- mios-src:b98245fa388a from usr/libexec/mios/storage/mios-backup-remote:129-134 -->

### Compresses bytes into a genuine Zstandard frame using the...

Compresses bytes into a genuine Zstandard frame using the zstd CLI or the
    python zstandard module.

    Raises:
        ValueError: when the compression level is outside 1-22.
        ZstdCompressionError: when an encoder subprocess fails or emits bytes
            that are not a valid Zstandard frame.
        ZstdUnavailableError: when neither real encoder is available. There is
            deliberately no zlib fallback: every payload labeled .chunk.zst must
            be decodable by an independent Zstandard implementation.

<!-- mios-src:c196a677f75b from usr/libexec/mios/storage/mios-backup-remote:196-207 -->

### Restore-side consumer

Restore-side consumer: decompresses a Zstandard frame produced by
    compress_data_zstd using the zstd CLI or the python zstandard module.

    Raises:
        ZstdDecompressionError: when the payload is not a Zstandard frame or
            fails integrity decode (corruption, truncation, mislabeled data).
        ZstdUnavailableError: when neither real decoder is available.

<!-- mios-src:3576549edf8e from usr/libexec/mios/storage/mios-backup-remote:251-259 -->
