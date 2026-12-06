# S4 Gold Vein
Launcher for **The Settlers 4 Gold** edition from GOG. It fixes compatibility issues with windows and linux (wine) and also enables higher resolutions in game. It also has some quality of life features, full list below. 

> [!IMPORTANT]
> It does not support the history edition from ubisoft connect. The only supported version is the Gold GOG edition v2.50.1516 build 10141202. This mod also requires the original game files, this does **NOT** distribute the game.

![launcher](images/Launcher.png)
![in game HD](images/InGameHD.png)

## Features

### Rendering

- DX11 wrapper fixing compatibility with modern PCs and enabling windowed mode
- HD patch for the in game rendering supporting any resolution
- Transparency - both in UI and the shadows in game

### Quality of life
- Skip the intro trailers
- Unlocking campaign missions since a lot of them are pretty buggy
- Game speed up to 10x

### Keybinds
- `F11` - Cycle the window mode in `Auto` display mode
-  `-` - Decrease the game speed
-  `+` - increase the game speed

## Requirements

- On **Windows** only `VC_redist` is needed, both x64 and x86, you should have these already.

- On **Linux** only wine is needed, `VC_redist` should be also installed on there by default.

## Installation

> [!IMPORTANT]
> This mod works by injecting a DLL with patches and function hooks into the game and modifying it's code. This technique is often used by malware which makes some anti viruses mark executables which do that on the spot. If you have any trouble with launching this, please add the launcher to the AV exceptions first (or build from source, if the file originates from your pc AVs often don't give a shit).

Download the [archive](https://github.com/Zydak/S4GoldVein/releases/download/v0.1/S4GoldVein.zip) from [Releases](https://github.com/Zydak/S4GoldVein/releases), unzip it, and run `GoldVeinLauncher.exe`. It can be executed from anywhere on the system, just make sure you don't place it in read only folder.

Same for linux, just run it through wine and it should work fine.

Tested on windows 10 and linux (wine 10.0 and 11.23 on both arch and debian), PC and laptop. Everything worked fine, if you have any issues please make an issue.

> [!NOTE]
> If you're running this on a tiling manager like dwm or i3 then it's recommended to launch in `Borderless` mode in the launcher and let the tiling manager shrink it or just play in fullscreen. Wine just doesn't get along with tiling managers. In case you still have some issues even on Borderless then enable virtual environment in wine. If you're running on normal desktop environment like windows, kde or gnome then `Auto` is recommended.

## Building

- [Install Rust on your PC](https://rust-lang.org/tools/install/).

- Run `rustup target add i686-pc-windows-gnu`

- if you're on linux you'll also need mingw installed to cross compile this.

- then run `cargo build --lib --release && cargo build --bin GoldVeinLauncher --release --features="serde, serde_json, eframe"`

- all set. Executables will be in `target/`.

## Errors

If the game fails to launch or you get any problems at all please make let me know. Just make an issue on github and I'll try to fix the problem.
