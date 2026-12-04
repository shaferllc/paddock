# Storage viewer and MinIO: manual checks (`/storage`)

**Data in:** `brew install minio` (or `paddock service install minio`, a direct download of MinIO's macOS binary),
`paddock service create files --engine minio`, then `scripts/seed-storage.sh`. It makes the bucket `paddock-demo`
(`README.txt`, `reports/2026/q1.csv`+`q2.csv`, `reports/summary & notes.txt`, `uploads/big.bin` 1.5 MB, `uploads/empty.txt`,
`uploads/café.txt`, and 250 files under `many/`). With no MinIO running the script prints "skip" and exits 0.
Open the page from Debug tools in the app (that passes the token). The demo site is `paddock-demos/demo-storage`.

**Service**
- `paddock service connection files` prints `AWS_ENDPOINT_URL=http://127.0.0.1:<port>`, `AWS_ACCESS_KEY_ID=minioadmin`, `AWS_SECRET_ACCESS_KEY=minioadmin`,
  `AWS_DEFAULT_REGION=us-east-1`, `AWS_BUCKET=local`, `AWS_USE_PATH_STYLE_ENDPOINT=true`, `FILESYSTEM_DISK=s3`.
- The API listens on `<port>`, the MinIO console on `<port>+1` (`http://127.0.0.1:<port+1>`, login `minioadmin`/`minioadmin`).
  `paddock service stop files` frees both; start/delete behave as for every other service.
- Credentials are the fixed catalog defaults (like RustFS), not generated per instance.
- `paddock minio bucket create media` -> "Created bucket `media`"; again -> "Already have bucket"; `paddock minio bucket list` shows it.
  Negative: `paddock minio bucket create Bad_Name` fails with "not a valid bucket name" and sends nothing.

**Browse**
- Service picker lists the running MinIO/RustFS; bucket picker lists `paddock-demo`. Root shows folders `many/ reports/ uploads/` then `README.txt` with size `19 B` and a local date.
- Click `reports/` then `2026/`: the breadcrumb reads `paddock-demo / reports / 2026`; `..` and the breadcrumb go back up; the `u` key goes up one level.
- `uploads/` > `big.bin` shows `1.4 MB`; `empty.txt` shows `0 B`; `café.txt` and `summary & notes.txt` render with the exact characters (no `&amp;`).
- `many/` shows "200 items so far" and a Load more button; clicking it brings the count to 250 and the button disappears.
- `.env snippet` shows the variables above with a Copy button; the secret reads `••••••••` without the token and `minioadmin` with it.
- Download (with the token): `README.txt` saves a file with the same bytes (`diff` it against the seed text). Without the token (open `http://127.0.0.1:9912/storage` bare) the buttons are disabled.

**Negative checks**
- `curl -s 'http://127.0.0.1:9912/storage/object?port=<port>&bucket=paddock-demo&key=README.txt'` -> 403 (no token).
- With the token header, `prefix=../` and `prefix=reports/../..` and `key=../x` and `key=reports/` -> 400 "invalid ...". `buckets.json?port=1` -> 400 "unknown or stopped S3 service".
- `curl -s -X DELETE .../storage/object?...` is refused; the object is still listed afterwards (the page never writes).
- Objects over 32 MB are not downloaded by the page (error "response larger than 32 MB"); use the console or `aws s3 cp`.

**LocalStack** is not offered: it ships as a Python package or Docker image, and this catalog only runs plain macOS binaries.

Automated: `cargo test -p paddock-core s3` (SigV4 AWS test vectors, ListObjectsV2/ListBuckets XML, prefix safety, a fake S3 for the request shape),
`cargo test -p paddock-core catalog`, `cargo test -p paddockd storage`, and `cargo test -p paddockd --test e2e_storage` (a real MinIO in a
sandbox; skips if the `minio` binary is absent). Live check of the client alone: `PADDOCK_LIVE_S3_PORT=<port> cargo test -p paddock-core live_minio -- --ignored`.
