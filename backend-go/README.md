# Go backend (backup)

The original Go implementation is kept here as a fallback. The primary backend
is the Rust crate in `../backend/`.

Build the Go image with:

```bash
BACKEND_IMPL=go ./build.sh test
```

For local development, the `sde/` and `generated/` entries are symlinks to the
primary backend's runtime caches. If they are missing, recreate them from the
repository root:

```bash
ln -s ../backend/sde backend-go/sde
ln -s ../backend/generated backend-go/generated
```

`static/` and `data/` are kept locally because Go embeds the static assets at
compile time.
