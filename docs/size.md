# Build size and delivery cost

Find what makes a build output large, price its downloads and stage smaller copies. These commands read built files and run no project code. Build first, then point them at a file or folder inside the project.

## Inspect a build

```sh
fast size --artifact dist
```

The result shows logical bytes, the file count, the 12 largest files and groups of identical files by SHA-256. Duplicates are information only because each path may be needed.

`size` writes nothing. The artifact cannot be the project root or contain links, special files, `.git` or nonportable names. The limit is 200,000 files and folders. A build that changes during measurement is rejected.

## Compare two builds

```sh
fast size --artifact dist --compare previous/dist
```

Keep the previous build inside the project. `size.baseline.changeBytes` is the net difference. For two directories, `size.baseline.paths` lists the 12 largest gains and 12 largest reductions by relative path. Counts include files with zero bytes. A renamed file is an addition and a removal. Two files of equal size may have different contents.

## Cap the size in CI

```sh
fast size --artifact dist --max-bytes 50000000 --json
```

| Exit code | Meaning |
| --- | --- |
| 0 | Within the limit |
| 3 | Over the limit |
| 1 | The check could not run |

Use `size` for a cap on the files as built. `optimize` also accepts `--max-bytes`, but it checks the result with staged copies in place, which your build does not have yet. It also exits 3 when it stages nothing.

## Estimate cost

This prices 100,000 downloads at 0.05 per GB.

```sh
fast size --artifact dist/app.zip --downloads 100000 --price-per-gb 0.05 --currency EUR
```

For a file of 1,000,000,000 bytes, that is 100,000 GB of transfer and 5,000 EUR. Add `--storage-per-gb 0.02 --months 12` to include storage at your rate.

- One GB is 1,000,000,000 bytes.
- `--downloads` is the total for the whole period. Each download fetches every byte of the artifact with no cache hits.
- `--months` applies to storage and defaults to 1.
- Write plain numbers such as `100000`. `--currency` is a three-letter label with no conversion.
- Compute, request fees, taxes, free tiers and other charges are excluded.
- With `--compare`, the estimate goes from the previous build to the current one.

## Stage smaller copies

```sh
fast optimize --goal size --artifact dist
```

A copy is kept only when it is strictly smaller and passes its content check.

| Type | Size limit | What changes | Common reasons to skip |
| --- | --- | --- | --- |
| PNG | 16 MiB | Pixel stream recompressed at level 9. Filters, colors and other chunks stay | Interlaced, animated, signed or unsupported chunks |
| ZIP | 64 MiB | Entries recompressed at level 9. Names, order and timestamps stay | Encryption, ZIP64, data descriptors, signing files, links, unsupported metadata |
| `.gz`, `.tgz` | 4 GiB compressed and at most 4 GiB minus one byte decompressed | Body recompressed at level 9. Header and footer stay | Multiple members, extra header fields such as BGZF, trailing or damaged data |

PNG repacking keeps the existing scanline filters, so an already compressed image may stay at its original size. ZIP entries are limited to 16 MiB each, 128 MiB in total and fewer than 10,000 entries. Archives nested inside a ZIP or tar are not recompressed. The gzip header is copied, so its compression hint can still describe the old level.

Empty files, hard-linked files and files with a detached signature beside them are skipped. So are protected package paths such as `.app`, `.apk`, `.ipa`, `.framework` and `META-INF`. The result does not list a reason for each skipped file.

## Prepare compressed web delivery

```sh
fast optimize --goal size --artifact dist --delivery brotli
```

Use `brotli` for `.br` files at quality 6 or `gzip` for `.gz` files at level 9. This covers HTML, JavaScript, CSS, JSON, source maps, SVG, XML, Wasm, web manifests, text, CSV and Markdown. It does not repack PNG, ZIP or gzip files, so run the previous command for those. A file with an existing sidecar of the same type is skipped.

Your server or CDN must do the following.

- Choose the sidecar only when the request's `Accept-Encoding` allows it.
- Set `Content-Encoding` to `br` or `gzip` and keep the original file's `Content-Type`.
- Send `Vary` with the value `Accept-Encoding`.
- Keep serving the original to other clients.
- Replace the sidecar whenever its original changes.

Fast Anything does not configure or test a server. Estimates assume downloads are uncompressed today, so the real saving is smaller if your server already compresses them.

## Keep only copies that lower cost

If you already use gzip on demand, try a per-file comparison against that baseline.

```sh
fast optimize --goal cost --artifact dist --delivery brotli --baseline-delivery gzip --downloads 50000 --price-per-gb 0.05 --storage-per-gb 0.02 --currency EUR
```

Supply the original web build without existing `.br` or `.gz` files. The reference uses gzip level 9 on eligible files only when that shrinks them. The trial uses Brotli quality 6 only when it beats the reference. Fast Anything decodes and checks each candidate. When optimizing for cost, the transfer gain must also pay for the added storage. Rejected files retain their reference sizes. The reference assumes the server compresses on demand and stores just the originals. Actual provider settings and traffic can differ.

`size.transferBaseline.bytes` is the transfer before the trial. `size.bytes` is the original logical size. `size.after` is the proposed transfer and `size.storedAfter` counts originals and staged copies. If extra storage has a cost and each download saves money, `size.cost.firstSavingDownload` is the first whole download count yielding a positive net saving. A tie is never counted as a saving. See the [Monaco Editor check](v4-benchmarks.md).

```sh
fast optimize --goal cost --artifact dist --delivery brotli --downloads 10000 --price-per-gb 0.05 --storage-per-gb 0.02 --months 12 --currency EUR
```

Supply at least one nonzero rate. Each copy must lower the estimate. A sidecar adds storage, so its transfer saving has to exceed that added cost. A storage rate alone never selects one.

## Use the results

The response gives `size.output`, a private folder outside the project, and `size.manifest`, which records source and output checksums. Paths inside the folder match paths in the project. `size.changes` shows up to 20 files and the manifest lists all.

1. Review the manifest.
2. Put a copy of the build in a fresh staging folder.
3. Add the staged files there. Repacked files replace their counterparts in that folder. Sidecars sit beside them.
4. Update affected signatures, checksums, integrity attributes and hashed file names.
5. Test that folder before releasing it.

There is no apply step. Your project and existing releases stay unchanged. Review your temporary copies separately when you are finished.

## Distributed and local storage

| Where | What to expect |
| --- | --- |
| Download | `size.after` shows bytes transferred if the copies are used |
| Hosting | `size.storedAfter` includes originals plus sidecars in delivery mode. Otherwise it assumes repacked files replace originals |
| User's disk | Recompressing ZIP or gzip does not shrink what gets extracted. A smaller PNG saves file bytes but not decoded image memory |
| Your machine | Staged copies take extra space |

All counts are logical file bytes, not disk blocks. Installed size, filesystem compression and provider billing rules are not measured.

## From a code agent

Call `fast_size` with `{"artifact":"dist"}` to inspect, or `fast_optimize` with `{"artifact":"dist","goal":"size"}` to stage copies. Option names use `compare`, `maxBytes`, `downloads`, `pricePerGb`, `storagePerGb`, `months`, `currency` and `delivery`. `compare` belongs to `fast_size` and `delivery` to `fast_optimize`.
