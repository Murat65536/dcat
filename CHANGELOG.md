# Changelog

## Unreleased

### Changed

- Models open several times faster, most of all large ones and binary STL and PLY files.
- Large models need much less memory.
- Large STL and PLY files are drawn faster.

## v1.9.0

### Added

- Vertex colors, so colored scans no longer show up grey.

### Fixed

- Closing the terminal window left dcat running in the background, using a whole CPU core.
- Textures were too dark on models without materials.

## v1.8.0

### Added

- Config file for keys, speeds, the background color, field of view and the defaults of most options. Start one with `dcat --print-config`.
- `--config` and `--no-config`.
- Switches can be turned off, like `--status-bar=false`.
- Homebrew: `brew install Murat65536/tap/dcat`.
- A message when there's no GPU and a software renderer is used, or none is installed.

### Changed

- `--controls` shows the keys you've set and the mouse controls.
- The whole model fits in narrow windows, so it looks smaller there.
- Dragging the mouse is equally fast in every terminal.

### Fixed

- Models without textures were far too dark.
- Large models and images crashed. dcat now loads whatever the GPU can hold, and explains when it can't.
- STLs with zeroed normals were black.
- Transparency in OBJ files was ignored.
- Some animated models had parts in the wrong place.
- `--model-scale` had no visible effect.
- `--no-lighting` changed colors.
- Dragging the mouse to the edge of the window could throw the model out of view.
