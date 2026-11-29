# The panel and the call bar

TwinCursor's everyday UI is two small surfaces, each meant for its own native window:

- **The panel** (`apps/desktop/src/Panel.tsx`), opened from the menu bar icon: who you are,
  Share my screen, Paste link, and the people you can call.
- **The call bar** (`apps/desktop/src/CallBar.tsx`), the only thing on screen during a call: a
  440 × 48 pill that grows downward for a knock, a control request, a notice or its menu.

Both read the same two things: the home view from the Rust side (`useHome`) and the call, built
by replaying `call_snapshot` and then listening to the engine (`useCall`, in `useSurface.ts`).
What each shows is a pure function, tested over every state: `panelModel` (`panelModel.ts`) and
`barModel` (`barModel.ts`). The components only draw what those return.

A window loads one surface with `?view=panel` or `?view=bar`; without `view`, the page is the
panel.

## In the app

The app lives in the menu bar. Each surface is its own native window, made hidden at launch so
it is ready the moment it is needed (`apps/desktop/src-tauri/src/windows.rs`; where they go and
when they show is decided in `surfaces.rs`, as plain tested functions).

| | The panel | The call bar |
| --- | --- | --- |
| Window | `panel`, 340 pt wide | `bar`, 440 pt wide |
| Height | Its content's, from 120 to 560 pt; the people list scrolls inside | Its content's, from 48 pt; it grows downward |
| Where | Centred under the menu bar icon, 6 pt below the menu bar, on the icon's display, kept 8 pt from its edges. Before the icon's place is known: top right of the main display | Where it was last dragged (kept with the app's settings), moved onto a display if that one is gone or it would hang off. At first: top centre of the main display, 12 pt under the menu bar |
| Shows | On a click on the icon, its menu's **Open TwinCursor**, the Dock icon, or launching the app (with focus); on a ring while not in a call (without focus) | Whenever a call is: starting, sharing, knocking, in a call, ending. Never takes focus when it appears |
| Hides | When it loses focus, on a second click on the icon, on Escape. Not while a sign-in it started is in the browser (it comes back when that ends) or a macOS permission prompt it brought up is showing | When the call is over |
| Level | Above other windows, on the current Space | Above other windows, on every Space and over full-screen apps |

- **The menu bar icon** is the mark as a template image (drawn in code, `mark.rs`), so macOS
  tints it for light and dark menu bars. A click opens or closes the panel; a right click or a
  Control-click opens its menu: **Open TwinCursor**, **Quit TwinCursor**.
- **Native look.** The windows are ordinary titled windows whose title bar shows nothing: no
  title, no traffic lights, no separator, and the page fills the window edge to edge. So macOS
  draws the corners, the hairline and the shadow, as for any window, in light and dark. Inside a
  window the surface drops its own radius, border and shadow (`.in-window` in `styles.css`), and
  the page and the window behind it are the surface's colour, so nothing else shows at the
  corners. No transparent windows and no private API. In the controlling state the row keeps
  its wash, keycaps and **Take back**; the red hairline is left out, since a line along the edge
  would be cut by the window's rounded corners.
- **Fitting.** The page measures the surface (`useWindowFit`, `inWindow.ts`) and the app resizes
  the window in one step, keeping its top edge: the panel hangs from the icon, the bar grows
  downward.
- **Focus.** Nothing is focused when a window shows or after it loses focus, so a stray Enter or
  Space can't press a button. The call bar doesn't become key when it appears, and its first
  click acts, so answering a knock takes one click and typing stays in the app you were in.
- **Dragging.** The call bar moves by its row's background; buttons in the row stay buttons.
- **Arming.** Let in and Allow wait a second from when the knock or request could be seen: the
  later of when it reached the bar and when the bar came on screen ([calls](calls.md)).
- **Quitting.** Closing or hiding a window never quits. **Quit TwinCursor** (in the panel's menu,
  the icon's menu, or ⌘Q) ends or leaves any call first, then quits.
- **Looking at the other appearance.** `TWINCURSOR_APPEARANCE=light` or `=dark` in the app's
  environment draws it that way whatever the system says, without changing System Settings.

### On Windows

The same two windows, with Windows' conventions (`native.rs`, `surfaces.rs`):

- **The tray icon** is in the taskbar's notification area: the mark in white on an indigo tile,
  since Windows doesn't tint tray icons and taskbars are light or dark. A click opens or closes
  the panel; a right click opens the same menu. No menu bar, and no taskbar button or Alt-Tab
  entry for either window (both are tool windows).
- **The panel stands on the taskbar** by the icon, 8 pt from it, centred on it and kept 8 pt
  inside the display's usable area; it follows a taskbar on the top, left or right edge too,
  and keeps its edge by the taskbar as it grows. Without the icon's place: bottom right of the
  main display.
- **The windows** have no title bar or frame. Windows 11 rounds their corners when asked;
  Windows 10 keeps them square, so the page draws a 1 px hairline in `--float-line` inside the
  edge (`.in-window[data-platform="windows"]`), with the system's shadow where Tauri gives one.
  The call bar is shown on top without activating it (`SW_SHOWNOACTIVATE`).
- **Placement in pixels.** Windows places windows in physical pixels, and each display has its
  own scale: a point on a 150 % display is 1.5 pixels. Rects are converted with the scale of the
  display their centre is on, so at 150 % the 340 pt panel is 510 pixels wide.
- **The panel is a guest's.** Where a Mac shows **Share my screen**, it says "Sharing from
  Windows isn't available yet. You can join a call with a link." and **Paste link** is the
  main button (unless a ring card holds it). People have no **Call** button. This comes before
  the invite list: on an invite-only server there is no **Ask to be invited** on Windows, since an
  invitation wouldn't let it share (`share` and `ring` refuse for the platform first, then for
  the invite). Signed out, it says
  "Sign in to join calls with a link." Rings, knocking and being in a call look as on a Mac, and
  so does the call bar's guest row (**Control**, F9).

## The panel

340 px wide, as tall as its content up to 520 px; the people list scrolls inside.

| State | What it shows |
| --- | --- |
| Not set up | "This build isn't connected to a server." and "See the self-hosting guide to set one up.", where "self-hosting guide" is a link-styled button that opens [the guide](self-hosting.md) in the browser (the address is fixed in Rust, `open_self_hosting_guide`) |
| Signed out | "Sign in to share your screen and call people." and **Sign in with GitHub**; a sign-in error as one line under it |
| Signing in | "Finish signing in in your browser…" and a quiet **Cancel** |
| Home | Rings on top ("**Sam Rivera** is calling", **Decline**, **Join**); **Share my screen**; **Paste link** with "Join with a link someone sent you"; **People**, one 36 px row each with a **Call** button |
| No people | "People you've been in a call with show up here." |
| Invite-only, not invited | In place of Share my screen, a note: "You can join calls with a link. Sharing your own screen is by invitation on this server." with a quiet **Ask to be invited**, which becomes the muted "Asked. You'll be able to share once you're added." (also on later launches). **Paste link** is the primary button, unless a ring holds it. People rows have no **Call** (calling means sharing); rings still show with **Decline** and **Join** |
| Starting | Share reads "Starting…", nothing moves |
| Sharing | "You're sharing your screen" with **Stop sharing**, the call link with **Copy link**; Call rings people into the call, and rows say "Ringing…" or "In the call"; a ring that went unanswered or was declined says "No answer" or "Declined" (muted) for 10 s after the panel first sees it, then the row shows **Call** again (`ringOutcomes.ts`) |
| Knocking | "Waiting for **Alex** to let you in…" with **Cancel** |
| In a call | "In **Alex**'s call" with **Leave** |
| Needs Screen Recording | "TwinCursor needs Screen Recording to share your screen." with **Open Settings**. Still refused after macOS was asked and you went to System Settings or tried again (also in an earlier launch of the same build, so the first Share after macOS reopens the app has it), or at the first ask when an older build had it: "macOS still says no. If TwinCursor is already on in the list, it may be the switch from an older copy." with **Open Settings** and **Reset and ask again** |
| Error, notice | One line each, closable; an error in the bad colour and stays until closed, a notice goes after 6 s (paused under the pointer) |
| Server problem | A muted line pinned to the bottom |

The header holds the mark, "TwinCursor" and your avatar, which opens: your name and @handle,
**Sign out** and **Quit TwinCursor**. Signed out, a More button opens a menu with only **Quit
TwinCursor**. There is no Settings page: the server comes with the call pass.

## The call bar

The row, left to right: a status dot (connected, reconnecting pulsing, not connected), up to
three faces overlapped by 6 px and "+N", one line that says what matters most now, then the
row's one button, **Mute**, **More**, and **Stop** (sharer) or **Leave** (guest).

| State | Line | In the row |
| --- | --- | --- |
| Nobody yet | "Sharing your screen" | **Copy link** ("Copied" for 2 s) |
| With guests | "With **Sam**", "With **Sam and Kim**", "With **Sam and 2 others**" | |
| Trusted | "**Sam** can take control" | **Take back** |
| Controlled | "**Sam** is controlling", in the bad wash with a bad hairline | ⌃ ⌥ ⌘ R keycaps, **Take back** (danger) |
| Reconnecting | "Reconnecting…" | |
| Guest knocking | "Waiting for **Alex** to let you in…" | **Cancel** in place of Leave |
| Guest watching | "**Alex**'s screen" | **Control** |
| Guest asked | "Asked for control…" (the face says whose call) | **Never mind** |
| Guest controlling | "Controlling **Alex**'s Mac" | F9 keycap, **Give back** |

While anyone is in control, the row drops the faces and More so the line, the hotkey and the
button fit. Names in the row are first names. Buttons keep their size and the line gives way,
but the faces go before a name is cut at all, and a name is never cut below about six characters
while there are keycaps to drop (`fit.ts`; Take back's tooltip still names ⌃⌥⌘R). WebKit cuts
text that is a fraction of a point too wide, so a seven-letter name in "… can take control" with
its faces showed five letters and "…" until the faces made way.

Sections under the row:

- **Knock** (`role="alertdialog"`): avatar, "**Sam Rivera** wants to join", @handle (nothing for someone without one; the name then
  sits centred beside the avatar); **Turn
  away**, **Let in with control**, **Let in**. Until the Rust side arms the knock, the two let-in
  buttons are off and a thin line runs across the card's top. More knocks queue below.
- **Control request**: "**Sam Rivera** wants to control your Mac", "They'll use your mouse and
  keyboard until you take control back", **Deny** and **Allow** (off for `ALLOW_AFTER_MS`, with
  the same line).
- **Needs Accessibility**: "TwinCursor needs Accessibility to give control." **Open Settings**.
  Shown after Let in with control, Give control or Allow found it missing; after an Allow, the
  request is turned down and a notice names who wasn't given control. The refusal itself isn't
  repeated as a notice. The app checks again while this shows (every 2 s at first, then less
  often, stopping after ten minutes until the next click), so it goes by itself once
  Accessibility is on.
- **Still refused**: once macOS was asked and you went to System Settings (Open Settings) or
  tried again, in this launch or an earlier one of the same build, or at the first ask when an
  older build had Accessibility, and macOS still says no: "macOS still says no. If TwinCursor is already on in the
  list, it may be the switch from an older copy." **Open Settings** (quiet) and **Reset and ask
  again**, which clears TwinCursor's own entry in the Accessibility list and asks macOS again.
- **Accessibility is on**: after Let in with control or Give control found it missing and it is
  on now, "Accessibility is on." with **Give control to Sam**, off for a second with the knock's
  line. Nothing is given until it is clicked. After a turned-down Allow, the notice "Accessibility
  is on. You can give control now." replaces the one that said it was missing.
- **Share again**: if the running share's engine still can't inject although the app's own check
  says Accessibility is on, the error reads "macOS says Accessibility is on, but this share can't
  use it yet. Stop and share again for it to take effect."
- **Notices**: errors first, then notices; at most two, each closable. A line another one says
  in full shows once, as the longer one: the switch to H.264 arrives from the engine and again
  from the app with "Control was reset…" added. A notice goes away by
  itself after 6 s, paused while the pointer is over it; an error stays until closed
  (`notices.ts`).
- **Menu** (More; closes on a second click or Escape): the call link and **Copy link**, the
  numbers in mono in three columns with **Copy numbers**, a row per guest with **Give control**
  ("Can take control" or "Controlling" once given), and "Your mic: …" with ⌃ ⌥ ⌘ M.

## Design rules

- Direction: fast, exact, companionable. Graphite surfaces, the icon's indigo as the only
  accent (on dark the primary button is off-white), keycaps for hotkeys, numbers in mono.
- One opaque surface per window (`--float`), a hairline and the floating shadow; never
  transparent, since the bar sits over other apps. Light and dark each have their own values.
- 13 px text, 12 px meta, names in 500, at most two text colours plus muted.
- Spacing on the 4 px scale; rows share a left edge; space for changing buttons is kept so
  nothing jumps. Motion uses the one easing curve, 180 ms, and stops for reduced motion.
- One primary button per surface; quiet buttons for the rest; danger only for Take back and the
  muted mic. A ring takes the primary from Share my screen.
- Long names truncate with an ellipsis; names are isolated (`<bdi>`) for right-to-left scripts;
  initials use one character for scripts without case.
- Copy is plain and short, in sentence case; no exclamation marks, no "please", no periods on
  labels and hints.
- Everything is reachable by Tab with a visible focus ring; cards are labelled alert dialogs.
- A window shows with nothing focused, so a stray Enter or Space can't act; the first Tab moves
  focus to the first control.
- Inside a window the window draws the corners and edge, so the controlled bar loses its red
  hairline and gets a stronger wash instead (`--bad-wash-strong`). The window grows to fit an open
  account menu and shrinks back when it closes (`fitHeight` in `inWindow.ts`).

## Seeing every state

`npm run dev` in `apps/desktop`, then open `http://localhost:5173/` with:

- `?view=panel&state=<name>`: `off`, `out`, `out-menu`, `signing`, `home`, `empty`, `many`, `ring`, `rings`,
  `needs`, `starting`, `hosting`, `rang-missed`, `rang-declined`, `knocking`, `joined`, `error`,
  `offline`, `uninvited`, `uninvited-asked`
- `?view=bar&state=<name>`: `alone`, `knock`, `knock2`, `knock-nohandle`, `with`, `trusted`,
  `controlling`, `asked`, `needs`, `menu`, `notice`, `g-knocking`, `g-watching`, `g-asked`,
  `g-controlling`, `reconnecting`, `muted`, `long-trusted`, `long-controlling`,
  `long-g-controlling`
- `?view=gallery&of=panel` or `&of=bar`: every state of a surface in a grid
- `?view=panel` or `?view=bar` without a state: the live mock with its dev panel;
  `?view=both`: the panel and the bar side by side on the live mock
- add `&frame=desktop` for a busy pretend desktop behind, `&theme=light` or `&theme=dark` to pin
  the theme, `&window=1` to see a surface as its native window shows it (edge to edge, in a frame
  of the height the window would be given), `&menu=1` to open the panel's account menu or the
  bar's menu in any state, `&platform=windows` to see any state as the Windows app shows it (no
  Share or Call; with `&window=1`, the square edge and its hairline)

An unknown state lists the valid ones. The states are plain data in `src/scenarios.ts` (a home
view and the engine output so far) and are also the fixtures for the view-model tests. Each
state can be clicked through: a small pretend Rust side (`src/scenarioBridge.ts`) answers the
flows.
