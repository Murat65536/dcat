# Building

## Requirements

- [Rust](https://rustup.rs/)
- A GPU with Vulkan drivers. Without one, as over SSH, in containers or on CI, dcat uses a slower software renderer instead. Windows has one built in, and on Linux it's Mesa's lavapipe (`mesa-vulkan-drivers` on Debian and Ubuntu)
- On Linux, zlib (`zlib1g-dev` on Debian and Ubuntu)

## Build

```sh
cargo build --release
./target/release/dcat model.glb
```

## Older Linux distributions

On Linux with glibc older than 2.38, the prebuilt Assimp library fails to link. Build it from source instead. This needs CMake:

```sh
ASSET_IMPORTER_FORCE_BUILD=1 cargo build --release
```

The same applies to `cargo install dcat`.
