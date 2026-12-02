# Beforeline

**Rewind a folder after a bad edit, rename, or sync.** Beforeline records file history in a local vault. Compare any two checkpoints, see which files moved or were overwritten, and recover the version you want into a fresh folder.

![Beforeline comparing checkpoints across an interrupted sync, with a modified Markdown file open in the text preview](docs/beforeline.png)

## Try it on Windows

Extract the ZIP and open `beforeline.exe` on a 64-bit Windows PC with DirectX 12. **Try the demo** opens a sample archive after an interrupted sync, with renamed files, missing data, and a Markdown edit you can compare line by line.

Create a vault outside the folder you want to protect. Turn on monitoring to capture settled changes as they happen, or record a checkpoint before running a bulk operation so you have a version to return to. Pick two checkpoints. Then recover the earlier checkpoint or a selected file and inspect the recovered copy in its own folder.

## What the vault captures

- Regular file contents, relative paths, and empty directories. Identical contents share a single stored copy.
- Content changes, additions, removals, and moves with an unambiguous content match. Short UTF-8 files can be compared line by line.
- Checkpoints while Beforeline is monitoring or when you request one. Edits can coalesce between checkpoints, and each checkpoint reads the folder over the duration of the scan.
- Recovery even if the protected folder is missing, as long as the vault still has the versions you need. The vault checks file size and BLAKE3 content before completing recovery.

Beforeline skips symbolic links and junctions. File permissions, times, alternate data streams, and hard-link relationships fall outside the recorded data. The vault stores readable copies on disk and grows as it records new versions.

## Command line

Use the executable from PowerShell or build it with `cargo build --locked --release`. The commands print JSON on standard output.

```powershell
.\beforeline.exe init --root .\Archive --vault .\Archive-Vault
.\beforeline.exe checkpoint --vault .\Archive-Vault --label "Before bulk rename"
.\beforeline.exe watch --vault .\Archive-Vault
.\beforeline.exe history --vault .\Archive-Vault
.\beforeline.exe verify --vault .\Archive-Vault
```

Use the IDs from `history` to compare versions, inspect a text file, or recover. `--into` takes an existing parent directory for a new recovery folder.

```powershell
.\beforeline.exe diff --vault .\Archive-Vault --from OLD_ID --to NEW_ID
.\beforeline.exe preview --vault .\Archive-Vault --from OLD_ID --to NEW_ID --path "Notes/Field protocol.md"
.\beforeline.exe recover --vault .\Archive-Vault --at OLD_ID --into .
```

Use `--path` more than once to recover specific files or directories together. `verify` exits with an error when the vault contains missing or corrupt content.

```powershell
cargo test --locked
```

[MIT license](LICENSE) · [Support on Ko-fi](https://ko-fi.com/finalpantasy) · [More projects](https://github.com/finalpantasy)
