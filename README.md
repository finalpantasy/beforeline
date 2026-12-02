# Beforeline · Local File History

**Rewind a folder after a bad edit, rename, or sync.** Beforeline records file history in a local vault. Compare any two checkpoints, see which files moved or were overwritten, and recover the version you want into a fresh folder.

**[Download Beforeline](https://github.com/finalpantasy/beforeline/releases/latest)** · [Support on Ko-fi](https://ko-fi.com/finalpantasy)

![Beforeline’s starfield interface showing a file timeline and Jarvis’s answer about an interrupted sync](docs/beforeline.png)

## Get started

| Platform | Package | Open it |
| --- | --- | --- |
| macOS | Choose `macOS-arm64` for Apple Silicon or `macOS-x86_64` for Intel. | Unzip and open `Beforeline.app`. Requires macOS 13 or later. The public build uses an ad-hoc signature. Gatekeeper may ask you to approve the app in Privacy & Security. |
| Linux | Choose `Linux-x86_64` or `Linux-arm64`. | Extract the archive and run `./beforeline`. The packages are built on Ubuntu 24.04 and use a Vulkan-capable desktop. |
| Windows | Choose `Windows-x86_64`. | Extract the ZIP and open `beforeline.exe` on a 64-bit Windows PC with DirectX 12. |

On Ubuntu, install any missing desktop libraries with `sudo apt install libxkbcommon-x11-0 libvulkan1 mesa-vulkan-drivers`. A desktop file-picker portal should be running if you use Wayland.

**Try the demo** opens a sample archive after an interrupted sync, with renamed files, missing data, and a Markdown edit you can compare line by line.

Create a vault outside the folder you want to protect. Turn on monitoring to capture settled changes as they happen, or record a checkpoint before running a bulk operation so you have a version to return to. Pick two checkpoints. Then recover the earlier checkpoint or a selected file and inspect the recovered copy in its own folder.

## Ask Jarvis

Open Jarvis with **Ctrl+K** on Windows and Linux or **Command+K** on macOS. Ask what changed, where a file last appeared, or which checkpoint to review before restoring. Jarvis reads the vault locally, cites the saved paths and checkpoints, and opens comparisons for you to inspect.

- **What was deleted?** counts removed files and opens the filtered comparison.
- **Find notes.txt** searches the most recent 64 checkpoints for saved paths.
- **Verify vault** checks stored content against its recorded size and hash.

**Read aloud** uses the system voice on Windows and macOS or `espeak-ng` on Linux. Use **Motion on/off** to pause the animated stars.

![The Beforeline file inspector displaying added and removed Markdown lines with recovery buttons](docs/inspector.png)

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
.\beforeline.exe ask --vault .\Archive-Vault --question "What was deleted?"
.\beforeline.exe recover --vault .\Archive-Vault --at OLD_ID --into .
```

Use `--path` more than once to recover specific files or directories together. `verify` exits with an error when the vault contains missing or corrupt content.

On macOS, the command-line executable is `Beforeline.app/Contents/MacOS/beforeline`. On Linux, use `./beforeline` from the extracted folder.

## Build and test

```sh
cargo test --locked
cargo build --release --locked
```

[MIT license](LICENSE) · [Space Grotesk license](assets/SpaceGrotesk-OFL.txt) · [More projects](https://github.com/finalpantasy)
