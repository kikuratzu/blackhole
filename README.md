# Black hole

A real-time, GPU ray-traced Schwarzschild black hole. Your open windows and
Firefox tabs float around it as panels: drag them, throw them into orbit, or
drop them through the event horizon. Light from everything is bent by the hole.

Press **M** to turn it into a **quasar**: the hole starts feeding hard and its
disk swells far out, white-hot at the centre, with golden spiral arms, dark
lanes of dust and a dusky haze at the rim, while narrow relativistic jets fire
from its poles (brighter where they head towards you). Press M again and the
jets break off and fly away while the disk shrinks back.

Programs can also run **inside** it: press **T** for a terminal (or **W** for
Firefox), and its window opens as a live panel you click, type and scroll in,
through the lensing. What you start from that terminal opens inside too.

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
`--quasar` to start as a quasar, or `--cinema` to start in cinema mode.

The panels of your desktop's windows and tabs are pictures: moving one, or
throwing it into the hole, never touches the window or tab it shows. What falls
in is only hidden (R brings it back).

Window capture works on Windows and on Linux with the niri compositor; on
other systems the demo panels are shown. Firefox tabs are read from Firefox's
session file. Nothing leaves your computer.

The panels follow your desktop: a window or tab you open grows in among the
others, one you close fades away, and a new title is drawn in. On niri every
screenshot passes through the clipboard (which is put back straight after), so
there a window's picture is taken when it opens; press **C** for fresh
pictures of everything. On Windows the pictures refresh on their own.

## Programs inside the black hole

On Linux the black hole is also a small Wayland compositor (as niri is, with
an orbit instead of tiles): programs started in it draw their windows into it,
and each window is a panel you use as you would on the desktop. Its pixels are
shown as the program drew them, without the film look.

- **T** starts a terminal inside (`$TERMINAL`, else kitty, foot or alacritty).
  Anything you start from it opens inside as well. kitty opens with a tab in
  the folder of each kitty terminal open on your desktop.
- **W** starts Firefox inside, with your profile. If Firefox is open on your
  desktop, W asks first: **W again** closes it there and opens it inside with
  all its windows and tabs (Firefox's own session restore brings them back).
- **/** or **Alt+Space** opens a search over the windows and tabs you have and
  the programs installed. **Enter** goes to the window or tab, or starts the
  program inside. If Firefox, Discord or Vesktop is open on your desktop,
  Enter asks first: Enter again closes it there and opens it inside (Firefox
  with its tabs, Discord still signed in).
- **Alt+Tab** switches between the programs inside, as on a desktop (held:
  Tab and Shift+Tab choose, letting go of Alt switches).
- `--run "program args"` starts a program inside when the black hole opens
  (more than once for more programs). Programs started with
  `WAYLAND_DISPLAY=blackhole-1` (the help shows the name) open inside too.
- **Click** into a program to use it: the keyboard goes to it, so the black
  hole's keys (H, Esc, ...) are its until you click empty space. Its right
  click, menus and scrolling work, through the lensing.
- Move a program's window by its **title bar**, as any panel. Throwing it into
  the hole only hides it: the program keeps running, and R brings the window
  back in front of you (R leaves windows you have put somewhere where they are).
- Quitting the black hole closes the programs inside it, so with any open,
  quitting asks twice.

Most programs run inside: GTK and Qt programs, Electron ones (VS Code,
Discord, ...), mpv, and, if
[xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite) is
installed (as niri uses it), programs that know only X11, such as Steam and
its games, Java and Wine programs, and xterm. These get an X display of the
black hole's own, which starts when the first of them does. Programs that run
one copy at a time (Steam, GNOME's apps, ...) open where that copy already
runs: close it on the desktop first.

Programs inside draw with the GPU where they can, into buffers in main
memory that the black hole reads as they are drawn, so browsers and terminals
take little processor time; each picture is still copied once, which games and
full-screen video feel. Not yet: games that capture the mouse (to turn a
camera), copy and paste with the rest of the desktop (between programs inside
it works), and this on Windows.

## Firefox tabs

Without help, tabs are read from Firefox's session file, which Firefox saves
every 15 seconds or so, so the tab panels follow your tabs with a delay. With
the Black hole Firefox extension (in the `firefox` folder) they follow Firefox
at once. The extension only tells the app which tabs are open: it never
opens, switches or closes a tab.

When Firefox runs inside the black hole, a **click on a tab** (or Enter on one
in the search) switches it to that tab. The black hole does this with
Firefox's own keys, as you could: Alt+1 to Alt+8 for the first eight tabs,
Alt+9 for the last, and for the others the tab strip (reached from the address
bar with Shift+Tab, where Ctrl+arrows move along without opening anything).
The tabs between are not loaded. Tabs of a Firefox on your desktop are never
switched: W moves Firefox inside first.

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
| Drag empty space / right-drag | orbit the camera |
| Scroll | zoom |
| T, W | a terminal, Firefox, running inside |
| Click into a program | use it; click empty space to stop |
| Click a tab | Firefox inside goes to it |
| /, Alt+Space | search windows, tabs and programs |
| Alt+Tab | switch between programs inside |
| Space, + / - | pause, speed up / slow down time |
| S, O, R | drop everything, put everything in orbit, reset |
| C | capture again: fresh pictures of all windows and tabs |
| M | switch black hole / quasar |
| L | cinema mode: widescreen bars, slow camera moves |
| F, H, Esc | fullscreen, help, quit |
