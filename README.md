# Black hole

A real-time, GPU ray-traced Schwarzschild black hole. Your open windows and
Firefox tabs float around it as panels: drag them, throw them into orbit, or
drop them through the event horizon. Light from everything is bent by the hole.

Press **M** to turn it into a **quasar**: the hole starts feeding hard and its
disk swells far out, white-hot at the centre, with golden spiral arms, dark
lanes of dust and a dusky haze at the rim, while narrow relativistic jets fire
from its poles (brighter where they head towards you). Press M again and the
jets break off and fly away while the disk shrinks back.

## Run

**Windows:** download `blackhole.exe` from the
[latest release](https://github.com/kikuratzu/blackhole/releases/latest)
and double-click it. Windows SmartScreen may warn about an unknown app:
click *More info* → *Run anyway*.

**From source (Linux or Windows):** install Rust from <https://rustup.rs>, then

```
git clone https://github.com/kikuratzu/blackhole.git
cd blackhole
cargo run --release
```

Add `--demo` to use sample panels instead of your real windows and tabs, or
`--quasar` to start as a quasar.

Window capture works on Windows and on Linux with the niri compositor; on
other systems the demo panels are shown. Firefox tabs are read from Firefox's
session file. Nothing leaves your computer.

## Controls

Press **H** in the app for the full list.

| Input | Action |
|---|---|
| Drag a window or tab | move it (scroll while dragging: push away / pull closer) |
| Release while moving | throw it: orbit or fall in |
| Drag empty space / right-drag | orbit the camera |
| Scroll | zoom |
| Space, + / - | pause, speed up / slow down time |
| S, O, R | drop everything, put everything in orbit, reset |
| C | capture windows and tabs again |
| M | switch black hole / quasar |
| F, H, Esc | fullscreen, help, quit |
