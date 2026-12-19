# Black hole

A real-time, GPU ray-traced Schwarzschild black hole. Your open windows and
Firefox tabs float around it as panels: drag them, throw them into orbit, or
drop them through the event horizon. Light from everything is bent by the hole.

Press **M** to turn it into a **quasar**: the hole starts feeding hard and its
disk swells far out, white-hot at the centre, with golden spiral arms, dark
lanes of dust and a dusky haze at the rim, while narrow relativistic jets fire
from its poles (brighter where they head towards you). Press M again and the
jets break off and fly away while the disk shrinks back.

It is filmed like a movie: the brightest light glows through the lens, with a
film grade and grain, and behind the hole the Milky Way's star clouds and dust
lanes are bent into rings around it. Press **L** for cinema mode: widescreen
bars, and when you leave it alone the camera slowly rises, sinks and moves in
and out as it circles.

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

To open it with a click from then on, install it once:

```
cargo run --release -- --install
```

This copies the program to `~/.local/bin` (Windows:
`%LOCALAPPDATA%\Programs\Blackhole`) and adds a *Black hole* entry to your app
menu (Windows: Start menu and desktop shortcuts). `--uninstall` removes them
again.

Add `--demo` to use sample panels instead of your real windows and tabs,
`--quasar` to start as a quasar, `--cinema` to start in cinema mode, or
`--close-on-drop` to start with X on.

Window capture works on Windows and on Linux with the niri compositor; on
other systems the demo panels are shown. Firefox tabs are read from Firefox's
session file. Nothing leaves your computer.

The panels follow your desktop: a window or tab you open grows in among the
others, one you close fades away, and a new title is drawn in. On niri every
screenshot passes through the clipboard (which is put back straight after), so
there a window's picture is taken when it opens; press **C** for fresh
pictures of everything. On Windows the pictures refresh on their own.

## Firefox tabs

Without help, tabs are read from Firefox's session file, which Firefox saves
every 15 seconds or so: the panels follow your tabs, but cannot switch to a
tab or close one. With the Black hole Firefox extension (in the `firefox`
folder) the tab panels follow Firefox at once, double-clicking one switches
Firefox to that tab, and with X on, throwing one into the hole closes it.

1. Install the app once with `--install` (see above). This also lets Firefox
   start it for the extension, and writes the extension, ready to add, to
   `~/.local/share/blackhole/blackhole-firefox.xpi` (Windows: next to the
   installed program). The extension and the app talk only through Firefox
   and this computer; nothing goes online.
2. Add the extension to Firefox:
   - **To try it:** open `about:debugging#/runtime/this-firefox`, click
     *Load Temporary Add-on…* and pick `blackhole-firefox.xpi`. It stays until
     Firefox restarts.
   - **To keep it** in Firefox ESR, Developer Edition or Nightly: set
     `xpinstall.signatures.required` to `false` in `about:config`, then open
     `about:addons`, and in the gear menu choose *Install Add-on From File…*
     and pick `blackhole-firefox.xpi`.
   - **To keep it** in regular Firefox, which only installs signed extensions:
     sign the `firefox` folder for free as an unlisted extension with
     Mozilla's
     [web-ext](https://extensionworkshop.com/documentation/develop/getting-started-with-web-ext/)
     (`web-ext sign --channel=unlisted`, with a Mozilla add-ons account), then
     install the signed `.xpi` the same way.

## Controls

Press **H** in the app for the full list.

| Input | Action |
|---|---|
| Drag a window or tab | move it (scroll while dragging: push away / pull closer) |
| Release while moving | throw it: orbit or fall in |
| Double-click a window or tab | switch to it (tabs need the Firefox extension) |
| X | windows and tabs you throw in are closed for real (off at start) |
| Drag empty space / right-drag | orbit the camera |
| Scroll | zoom |
| Space, + / - | pause, speed up / slow down time |
| S, O, R | drop everything, put everything in orbit, reset |
| C | capture again: fresh pictures of all windows and tabs |
| M | switch black hole / quasar |
| L | cinema mode: widescreen bars, slow camera moves |
| F, H, Esc | fullscreen, help, quit |
