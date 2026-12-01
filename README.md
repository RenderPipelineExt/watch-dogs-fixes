# watch-dogs-fixes

Minimal modular `dinput8.dll` proxy mod in Rust for **Watch Dogs (2014)** with configurable fixes:

- **Skip Intro (`skip_intro`)**: skips the Ubisoft intro video, legal/epilepsy wait timer, title logo animation, and "Press Any Key" screen to land directly on the Main Menu.
- **High-FPS Cloth Physics Fix (`cloth_physics_fix`)**: fixes coat/cloth physics breaking at frame rates above 30 FPS (60/120/144/240+ FPS) while keeping `<=30` FPS and Focus slow-mo intact.
- **Mouse Acceleration Fix (`mouse_acceleration_fix`)**: removes the built-in squared response curve on mouse look (turn speed growing with the square of mouse speed, which made slow movements sluggish and choppy), so camera rotation is linear in mouse movement. Gamepad response is unchanged.

## Configuration

On first launch, the mod automatically creates `watch-dogs-fixes.ini` next to `dinput8.dll`:

```ini
[patches]
skip_intro = true
cloth_physics_fix = true
mouse_acceleration_fix = true
```

Set any patch to `true` or `false` and restart the game to toggle it.

## Build

### Cross-compiling from Linux (MinGW-w64)

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

Output: `target/x86_64-pc-windows-gnu/release/dinput8.dll`

### Native Windows

```powershell
cargo build --release
```

Output: `target\release\dinput8.dll`

## Install

1. Copy `dinput8.dll` into your game's `bin/` directory (next to `watch_dogs.exe`).
2. **Linux (Wine / Proton / Bottles):** Add a DLL override for `dinput8` → `native,builtin` (`WINEDLLOVERRIDES="dinput8=n,b"`).
3. Launch the game once to generate `watch-dogs-fixes.ini` in `bin/`, or create it manually to customize which patches are active.

## License

Licensed under the [GNU General Public License v3.0](LICENSE).
