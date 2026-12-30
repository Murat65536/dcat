# dcat

A 3d model viewer for the terminal

<img width="1092" height="614" alt="loop" src="https://github.com/user-attachments/assets/e0c3bb1e-a8f3-4cc6-bb7a-cca1505ab9c6" />


https://github.com/user-attachments/assets/ca47ea52-6a46-4ac2-8c9f-430fc9ea9865

## Install

Linux and macOS:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Murat65536/dcat/releases/latest/download/dcat-installer.sh | sh
```

Windows:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/Murat65536/dcat/releases/latest/download/dcat-installer.ps1 | iex"
```

With Homebrew: `brew install Murat65536/tap/dcat`. With Cargo: `cargo install dcat`. To build from source, see [BUILD.md](BUILD.md).

## Usage

```sh
dcat model.glb
dcat --once model.glb             # print one frame and exit
dcat --image out.png model.glb    # save one frame as an image
```

It opens glTF, FBX, OBJ, STL, PLY, COLLADA and most other formats
[Assimp](https://github.com/assimp/assimp) can read.

Run `dcat --help` for options and `dcat --controls` for the keys.

## Configuration

Keys, speeds, the background color and the defaults for most options can be
changed in `~/.config/dcat/config.toml`, or `%APPDATA%\dcat\config.toml` on
Windows. To start from a file with every setting and its default:

```sh
mkdir -p ~/.config/dcat
dcat --print-config > ~/.config/dcat/config.toml
```

For example, to move with ZQSD on a French keyboard:

```toml
keyboard_controls = true

[keys.general]
quit = "esc"

[keys.first_person]
forward = "z"
left = "q"
```

Command-line options override the file. Switches it turns on can be turned off
with `=false`, like `--status-bar=false`.
