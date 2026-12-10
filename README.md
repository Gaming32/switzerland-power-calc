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

## The database

Ratings, their history, and the progress of any ongoing tournament are all stored in one SQLite database. By default, it's `switzerland-power-calc/switzerland.db` in your local data directory (`~/.local/share` on Linux or `%LOCALAPPDATA%` on Windows). Set `DATABASE_PATH`, either as an environment variable or in `.env`, to store it elsewhere.

Create an empty database with `switzerland-power-calc init`, or create one from old CBOR databases, ordered from oldest to newest:

```shell
switzerland-power-calc import after68.cbor after69.cbor
```

Run a tournament with `switzerland-power-calc sendou <tournament-id>`. If it gets interrupted, run the same command to resume it. Running it for the latest finalized tournament redoes that tournament from scratch, including its Discord messages. If a tournament was canceled, or you started the wrong one, use `switzerland-power-calc abandon <tournament-id>`. Don't run a tournament that's already included in an imported database, as it would be counted twice.

### Synced folders

Don't put the database itself in a synced folder, such as OneDrive, because files being synced while SQLite is using them can corrupt the database. Instead, set `DATABASE_BACKUP_PATH` to a file in the synced folder, and a copy of the database will be saved there after each import, name migration, and finalized tournament.
