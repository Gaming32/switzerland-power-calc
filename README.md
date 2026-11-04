# switzerland-power-calc

The underlying Switzerland Power system for the Switzerland tournament series.

## Building on Windows

```shell
cargo binstall cargo-vcpkg
cargo vcpkg build --manifest-path switzerland-power-animated/Cargo.toml
cargo build --release -p switzerland-power-calc
```

## Building on Linux

First install the development packages for SDL2, SDL2_image, and SDL2_ttf. Then just run `cargo build --release -p switzerland-power-calc`.
