# Monaco Editor distribution size

From the root of a built V4 checkout run the command below with Node and tar available.

```sh
node scripts/qa/feats/monaco/reproduce.mjs --fetch
```

The opt-in download uses [monaco-editor 0.58.0 from npm](https://www.npmjs.com/package/monaco-editor/v/0.58.0). The runner checks the embedded SHA-512 before extracting only the license, package metadata and `package/min` under the ignored `target/feats/monaco-lab`. For offline use, supply `--archive FILE` or place `monaco-editor-0.58.0.tgz` under `target/feats/data`. No package scripts run.

The program separately stages gzip level 9 and Brotli quality 6 copies with `fast optimize --goal size --artifact package/min --delivery CODEC`. It checks every staged file by decoding it and directly comparing all bytes, measures uncompressed fallbacks at original size, and rechecks every source hash after each pass. The order-independent file inventory is sorted by path before hashing. The measurements describe a hypothetical transfer of every file in the distribution. A page may load only part of it. A server must negotiate compression, and network headers, caching, request counts and latency are outside the measurement.

The full distribution has 141 files totaling 17,859,445 bytes. Each method kept 128 smaller copies. The totals including the 13 unchanged files were 4,085,738 bytes with gzip and 3,611,174 with Brotli. Serving Brotli alongside originals requires 21,470,489 logical bytes on the server. An installed copy is unchanged. Read [size and cost](../../../../docs/size.md) for rate assumptions.

The third pass adds `--delivery brotli --baseline-delivery gzip`. For each file the independent check takes the smaller of the two previous measurements and compares it with V4’s choice. The result uses 127 Brotli files, one gzip fallback and 13 uncompressed files. Total transfer is 3,603,075 bytes. Server storage including originals is 21,417,752 bytes with gzip generated on demand. The size comparison excludes compute and transmission overhead.
