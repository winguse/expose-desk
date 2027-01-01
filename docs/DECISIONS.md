# Decisions

Owner decisions unless marked *(technical)*. Technical decisions can change if there is evidence; update this file.

| # | Decision | Reason |
|---|---|---|
| 1 | Media uses WebSocket + WebCodecs | expose-rs carries only TCP. WebRTC media needs UDP. Decision 66 adds a direct way. |
| 2 | macOS only | Scope |
| 3 | Rust only, smallest code size and resource use | Owner goal |
| 4 | Use the expose-client protocol. The server does not change. | Existing servers must work. |
| 5 | End-to-end encryption by default. There is no off switch. | The server ends TLS and can see the traffic. |
| 6 | Regular macOS app with UI and QR code. CLI always available. | Replaces the first "no GUI" idea. |
| 7 | Name `expose-desk`, AGPL-3.0, credit to TailRemote | TailRemote code is a reference. |
| 8 | One viewer at a time. A new login replaces the old viewer. | Simple |
| 9 | Out of scope: lock-screen unlock, stylus, translations, Wake-on-LAN, auto-update, peer list | Scope |
| 10 | *(technical)* HTTP and WebSocket run in process, on tunnel streams | No port opens. |
| 11 | *(technical)* `tokio` current-thread, `tokio-tungstenite` with `native-tls` | One WebSocket library for tunnel and viewer. TLS comes from macOS. |
| 12 | *(technical)* `ring` for all cryptography | One crate covers the algorithms that WebCrypto also has. |
| 13 | *(technical)* `objc2` crates for macOS APIs | Direct bindings, no Swift or C code. |
| 14 | *(technical)* Skip frames before encoding, never after | A skipped input frame does not break the decoder, so no new keyframe is necessary. |
| 15 | *(technical)* `expose-common` from the expose-rs repo, pinned by commit | Reuses the frame code. `expose-client` cannot be reused: it always connects to a TCP upstream. |
| 16 | *(technical)* `qrcodegen` for QR codes | Small, no dependencies |
| 17 | *(technical)* H.264 is limited to 3840x2304 | On an M4 Max, the low latency encoder silently drops all frames at 4096x2304. |
| 18 | *(technical)* Only H.264 uses VideoToolbox low latency mode | It made 4K HEVC slower (19 ms, not 9 ms) and dropped a frame. |
| 19 | *(technical)* Audio is Opus only | AudioToolbox encodes it, so AAC is not necessary in the host. |
| 20 | Touch devices start in trackpad mode | Owner request. The setting can turn it off. |
| 21 | *(technical)* "Fit screen" mirrors only the display that the viewer shows, to one virtual display with the shape of the viewer's screen | A normal virtual display is an empty desktop. With mirroring, the windows of the user are on it. Owner decision: the other displays do not change, except after a double tap (decision 43). |
| 22 | *(technical)* The viewer draws a small dot at the pointer position while a finger moves it | The pointer in the video is late by the network delay. |
| 23 | The privacy screen stays on after a disconnect | Owner decision. The Mac stays protected and available. |
| 24 | *(technical)* The privacy screen lets only marked events pass | The input of the viewer goes through the same event path as the real keyboard. |
| 25 | The privacy screen is dark until a person touches the Mac | Owner request: no text that is always in one place, and less power. A display that sleeps cannot be captured, so only the backlight goes off. |
| 26 | *(technical)* The privacy screen puts external displays in standby over DDC/CI | Tested on a Dell S2722QC: macOS does not notice it, so the windows and the picture for the viewer stay. A display without this command is disabled with a private function, but only while Fit screen replaces it, because macOS would move its windows. |
| 27 | A `v*` tag builds a GitHub release | Owner request. Apple Silicon only. Signed with the certificate in the `SIGN_CERT` secret, or ad-hoc. No notarization. |
| 28 | The random password stays until the user makes a new one | Owner request. A saved link or home screen app continues to work. |
| 29 | The QR code contains a one-time code that is valid for 30 seconds | Owner request. A photo of the screen must not give permanent access. |
| 30 | The password page can scan the QR code | Owner request. A home screen app does not get the link from the camera app of the phone. |
| 31 | WebAssembly only for the QR code reader (`rqrr`) | Owner request: WebAssembly where it helps. Measured: the browser already decrypts (0.02 ms for a frame), decodes and draws with native code, and the JS for a frame takes less than 0.001 ms. WebAssembly would only add copies. |
| 32 | Scroll speed setting for touch (normal = 3 times the finger), and gestures as on a Mac trackpad, but three fingers left or right change the display | Owner request. The settings page lists the gestures. |
| 33 | *(technical)* The privacy screen hides the pointer with a private window server property | The pointer is above all windows, and only the active app can hide it with the public function alone. A hidden pointer is not in the capture, so the viewer draws the image that the host sends. |
| 34 | The bar shows the windows of the shown display, one icon for each window | Owner request. See decision 46. |
| 35 | *(technical)* Windows come to the front through Accessibility, with the private `_AXUIElementGetWindow` | macOS does not let a background app activate others, and there is no public way from a window number to its Accessibility element. |
| 36 | The viewer follows the active window to its display. A double tap on the window strip shows the windows of all displays. | Owner request. |
| 37 | The Mac is mute while the viewer plays its sound | Owner request. It uses the mute of the output. If the app crashes, the Mac stays mute until a person turns the sound on. |
| 38 | HDR is automatic: it is on if the browser, its screen and the shown display support it | Owner request. No setting. It needs macOS 15. |
| 39 | *(technical)* The HDR video has false colour tags (sRGB), and the viewer decodes the PQ curve with WebGPU | Measured in Chrome 159: a 2D canvas and a video with true tags lose everything that is brighter than white. With this method, a display showed 19 times white. |
| 40 | Picture in picture is a normal video window that only shows the picture | Owner request. It also works while the tab is hidden. Browsers give a small window that accepts input only on desktop Chrome. |
| 41 | In a home screen app on iOS, picture in picture opens Safari with a one-time code in the link | Owner request. The viewer makes the code, because iOS can block a link that opens later than the tap. Tested on an iPhone: a `_blank` link and `window.open` do not work, only Safari does. The user must tap one time in Safari, because a browser starts picture in picture only after a tap. |
| 42 | The active window fills the shown display. A menu button changes this. It is on by default if the main pointer of the device is a finger. | Owner request, and the owner selected this and not macOS full screen or a zoom in the viewer. The windows get their old size after the session. |
| 43 | A double tap on "Fit screen" makes all displays of the Mac mirror the fitted display | Owner request: the Mac has only one display, with the shape of the viewer's screen. *(technical)* Mirroring and not turning the displays off: it uses a public function, and macOS moves all windows to the one desktop. |
| 44 | With touch, the full screen button hides all buttons until the user touches the handle. It is also there on an iPhone and in a home screen app. | Owner request. |
| 45 | With more than one screen on the viewer, a double tap on "Fit screen" gives the Mac one display for each screen | Owner request, prototype. *(technical)* Only browsers with the Window Management API (desktop Chrome and Edge). All displays mirror the fitted one, and each other one is a virtual display. All streams use the same connection. |
| 46 | All devices have the same buttons in bars beside the picture. There is no floating menu. Small screens have two bars, above and below. Large screens have one row at the top. A row that scrolls fades at its end, and its end always cuts a button, to show that there are more. A tap on the stack of app icons shows the windows in the same row, in place of the buttons. The other buttons are in that row too, the common ones first, and the row scrolls. | Owner request, after a different remote desktop app. The bars do not cover the picture. *(technical)* Back, forward, reload and new tab are there only for browsers, because Cmd+[ changes text in some editors. In landscape on a phone, the bars are at the sides. A web page cannot hide the iOS status bar, and it cannot use the area beside the Dynamic Island, so the top bar is below it and uses the full width. At the end of the windows, a button opens the Mac's list of all apps. |
| 47 | The privacy screen is on by default after a login. Each device remembers if the user turns it off. | Owner request. |
| 48 | The user can add and remove shortcuts. Each device keeps its own list. | Owner request. |
| 49 | The Dock button sends Option+Cmd+D | Owner request. *(technical)* It is the macOS shortcut that turns "automatically hide the Dock" on or off, so the Dock stays until the next tap. |
| 50 | *(technical)* In full screen with a mouse, the bar is hidden. It comes when the pointer stops on a small handle at the top, in the middle. | The picture gets the full screen, so Fit screen has the correct shape. The middle of the Mac menu bar is usually empty, and the Dock is at the bottom. |
| 51 | *(technical)* On an iPhone home screen app, the viewer remembers the height above the keyboard for each orientation, and estimates it if it is not known | After a rotation, iOS reports only the bar above the keyboard until the user starts the app again. The estimate is from an iPhone 15 Pro. A hardware keyboard then also gets this space. |
| 52 | A small map shows the visible part if the picture is larger than its area. The user can drag it. | Owner request. *(technical)* In trackpad mode the Mac pointer comes along, because the next movement would bring the old part back. |
| 53 | The microphone and the camera of the viewer are not inputs of the Mac | Owner decision after a study: [MIC-CAMERA.md](MIC-CAMERA.md). |
| 54 | Touch has a third mode: touch screen. One finger scrolls, and the content stays below it. A tap clicks, a hold is a right click, a hold and move drags. | Owner request. *(technical)* macOS has no touch screen input, so the viewer sends scroll and mouse events. Decision 75 makes them a gesture. |
| 55 | With the privacy screen on, the viewer draws the pointer for touch only in trackpad mode | Owner request. In the other modes it does not move with the finger. |
| 56 | The key bar has a password field, and the viewer types its text on the Mac. It does not press Return. | Owner request: password managers fill only a real, visible password field. The page has only this field or the normal text field, never both, because iCloud Keychain also filled the user name in the text field. |
| 57 | The viewer shows the letters of an input method (for example Pinyin) while the user types them | Owner request. The real text field is not visible, so typing errors were not visible. |
| 58 | Touch has a fourth mode: Pencil (direct touch). The mouse button is down while one finger touches, so a finger or a stylus can draw. Two and three fingers do the same as in the other modes. A hold is not a right click. | Owner request. *(technical)* The button goes down after 80 ms or 8 pixels, so that two fingers do not draw. The line starts where the finger landed. |
| 59 | In the Pencil mode, an Apple Pencil sends pressure and tilt. Other touches do nothing while it draws. | Owner request. *(technical)* The Mac gets the public tablet events of macOS, as from a pen tablet. Real touch events need macOS 27 and a permission from Apple. Only Safari gives the values of the pen, in its touch events. Known limit: web pages in Safari **on the Mac** get no pressure or tilt. Safari 27.0 reports each pen as a mouse with pressure 0, also if the event of macOS has the values. We cannot fix this. Use Chrome or a drawing app on the Mac. |
| 60 | In the mode "Follow finger" (the pointer goes to the finger), one finger that moves drags. It does not only move the pointer. A hold without movement is still a right click. | Owner request: a touch is a click, not a hover. |
| 61 | If only a part of the picture is visible, the map (decision 52) is a small live picture at the end of the top bar, after Settings. It does not scroll out of the bar. While the user holds it, a larger map shows beside it. A double tap keeps the larger map open, until the next double tap. | Owner request. The open map still goes to the other side if the trackpad pointer comes near. |
| 62 | On the map and its button, the visible part moves as far as the finger moves. It never jumps to the finger. | Owner request. *(technical)* The button is near the edge of the screen. After the visible part stops at an edge, the way back starts at once, so the user can get to all parts in one hold. |
| 63 | A tap on the open map moves it to the next of the 4 corners, clockwise. A double tap on it changes between two sizes. | Owner request. *(technical)* The move waits 350 ms, because the tap can become a double tap. |
| 64 | A tap on the status indicator (delay) moves it to the next corner, clockwise. A double tap shows or hides the data rate and the frame rate. | Owner request. *(technical)* It moves away only from the trackpad pointer, as the map does. If it also moved away from a mouse or a finger, the user could not tap it. |
| 65 | On small screens, the key bar is above the bottom bar and does not replace it | Owner request. The buttons for windows and apps stay available while the user types. |
| 66 | If possible, the viewer connects directly to the Mac with WebRTC. If not, the tunnel carries all. The dot of the status indicator flashes while the connection is direct. | Owner request, for less delay. *(technical)* Data channels and not WebRTC video: HDR (decision 39), the codecs and the rate control stay the same for both ways. |
| 67 | The direct connection has three settings. Default: no STUN or TURN server, but all addresses of the Mac, also public ones. Use STUN / TURN: a list of servers that the user can change. If it is empty, it gets the STUN servers of Cloudflare and Google. Off: only the tunnel. If the direct connection fails, the viewer shows a hint. | Owner decision. No TURN server is in the list, because there is no good public one without an account. *(technical)* Only the viewer uses the relay, because one side is sufficient, and browsers have TURN. |
| 68 | *(technical)* `str0m` with `apple-crypto` for WebRTC | A Rust library without its own sockets or threads. The TailRTC code of TailRemote is 11,000 lines of C and needs Mbed TLS. Measured in a test program: Apple's crypto is 0.7 MB smaller than the other choices. The binary of the app grows from 1.5 MB to 2.8 MB. It needs the Swift compiler of Xcode for the build. |
| 69 | *(technical)* `libc` for `getifaddrs` | The list of local addresses. It was already an indirect dependency. |
| 70 | The quality adapts to the network on both ways: first the bitrate, then the size of the picture | Owner request. *(technical)* The gate already reduces the frame rate. See "Rate control" in the architecture. |
| 71 | The details of the status indicator (double tap) show the addresses, the video values, and graphs of the last 60 s: frame rate, data rate with the target bitrate, and delay | Owner request. *(technical)* The host sends its values each second, also without the details, so that the graphs have a history when they open. |
| 72 | A double tap on the stack of app icons, or on the row of windows, changes between the windows of all displays and of this display | Owner request. |
| 73 | A long press on the icon of a window opens a menu: move to a display, split left, right, top, bottom, hide, close, quit. A split turns off "active window fills the display". | Owner request. *(technical)* A right click does the same. The viewer then shows the display of the window. |
| 74 | In the key bar, one button before Cmd has the four arrow keys. Each step of a drag on it is one key, relative to the last step. If the finger stops, the key repeats. During the drag, the button has a color, and the last key shows above the key bar. The keys have the Mac symbols as icons, but Home and End are text, because their symbols are not clear. | Owner request. *(technical)* Shift, Option and Cmd of the key bar stay down until the drag ends, so that a drag can select text. |
| 75 | In the touch screen mode, one finger moves the content of the Mac as on a real touch screen: in all directions, it glides after a flick, and it bounces at the end. A tap directly before does not make it a drag. | Owner request. *(technical)* Scroll events with the phases of a trackpad. Marionette sends real touches, but only to macOS 27.3 or later, through the virtual touch screen of Apple's Screen Sharing. An app needs a permission from Apple for one. |
| 76 | One button goes through all apps in the row of windows, in its order. It replaces the button for Cmd+Tab. | Owner request. Cmd+Tab only changes between the last two apps. *(technical)* It activates the window of the app that was active last. |
| 77 | On a large screen, the windows are always beside the buttons if there is space for all of them. If not, they are in the stack (decision 46). | Owner request. |
| 78 | A pinch on the trackpad of a computer goes to the Mac. With Option, it zooms the video. | Owner request: both are necessary. *(technical)* A key is clear, and a guess from the content is not. macOS has no public way to make a pinch event, so the host sets the fields that the events of a real trackpad have. |
| 79 | Audio is on by default in the viewer. This device remembers the choice. The sound starts after the first click or key. | Owner request. *(technical)* Browsers play no sound before a user action. |
| 80 | A button turns clipboard sync off. It is on by default. When off, a paste uses the clipboard of the Mac, and **Send clipboard text** still sends. | Owner request. |
| 81 | In full screen with a mouse, a pin button keeps the bar above the picture (see decision 50). | Owner request. |
| 82 | No password. A client needs a one-time QR code or link, and gets its own secret from the Mac, which can revoke it. Replaces decisions 28 and 30 (password page). | Owner request. *(technical)* All secrets are random, so protocol version 2 has no PBKDF2 and the Mac can check many grants quickly. |
| 83 | A new code is view only, for one session. The user selects control, a longer time, and if other viewers stay connected. | Owner request |
| 84 | Several viewers can see the Mac, and one controls it. A new controller moves the old one to view mode. Replaces decision 8. | Owner request |
| 85 | The Mac selects what a client shows in view mode: a new virtual display (with a position) or a copy of a display. The client cannot change it. It sends only its screen size and zoom. View mode has one row of buttons and a full screen. | Owner request: displays are managed on the Mac. The default is a copy of the main display: a client that connects makes no virtual display. |
| 86 | The privacy screen has the name "Curtain mode". The code and the protocol keep the old name. | Owner request |
| 87 | The Mac names a client `session_<date>_<time>`. The user of the Mac can rename it. | Owner request |
| 88 | The menu has **Disconnect All and Pause** / **Resume** and **Preferences…**, and no **Copy Link**. The window has no separate status header: the state is in the client list. | Owner request |
| 89 | A client that gets the right to control also gets the control at once | Owner request |
| 90 | A virtual display stays until the user of the Mac or a controller removes it. Several viewers can show it. Its size follows one client, which the Mac selects. A controller that presses "Fit screen" on it gives it its own size, and that stays. | Owner request. *(technical)* A new client uses a display whose client is gone, so that they do not collect. |
| 91 | Keeping the other viewers connected is one setting of the app, not of each client. It is off by default. | Owner request |
| 92 | The user of the Mac can change when the access of a client ends | Owner request. *(technical)* "Until revoked" stays as a third choice. |
| 93 | The window has three tabs, can change its size, and a picture of the displays to drag | Owner request |
| 94 | The window looks as other settings windows of macOS, and has no Save button. The user can rename a virtual display. | Owner request. *(technical)* A change of a setting restarts the session, as before. |
| 95 | A configurable hot key does "Disconnect All and Pause". The default is `ctrl+option+cmd+x`, and the user can remove it. Only the menu or the CLI resumes. | Owner request. *(technical)* Carbon `RegisterEventHotKey` needs no permission. |

## Known risks

- **Active window fills the display:** if the app crashes or is killed, the windows stay large. A window in a different space also stays large.
- **HDR:** it depends on WebGPU in the browser. If the GPU stops, for example in the background on a phone, the session continues without HDR until the page loads again.
- **Picture in picture:** iOS does not permit it in a home screen app, only in Safari ([WebKit bug 303885](https://bugs.webkit.org/show_bug.cgi?id=303885)). See decision 41.
- **Virtual display:** private Apple API. A macOS update can break it. Not possible in the Mac App Store.
- **Permissions:** macOS connects permissions to the code signature. Ad-hoc signed builds lose them after each rebuild. `make cert` makes a local certificate against this. The Keychain still asks after each build, because it keeps the hash of each build without a certificate from Apple. With an Apple Development certificate it keeps the team. The GitHub releases are ad-hoc signed without the `SIGN_CERT` secret.
- **Packet loss:** TCP stops all later data until the lost packet arrives. Expect lag spikes on bad networks. The data channels
  are also reliable and ordered, because a lost frame needs a large keyframe. If the last packets before a pause are lost, `str0m`
  repeats them only after about 1 s.
