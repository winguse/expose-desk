# Microphone and camera of the viewer as inputs of the Mac

Status: **not planned** (owner decision 53). This note keeps the results of a short study, for a possible later start.
Nothing here was built or measured. Check the facts about macOS and browsers again before you use them.

## Goal

Zoom and other meeting apps on the Mac use the microphone and the camera of the viewer's device.

## Result

It is possible. The microphone is easy. The camera is difficult because of the Apple signing rules, not because of the transport.

| | Microphone | Camera |
|---|---|---|
| Necessary on the Mac | A virtual sound device | A CoreMediaIO Camera Extension (macOS 12.3 or later) |
| Available software | BlackHole: the host plays the sound into it, and the meeting app uses it as microphone | OBS has a virtual camera, but no official interface for other apps |
| Signing | Not our task with BlackHole | A paid Apple Developer account and notarization. The user must approve the extension in System Settings. |
| Work | Small | Large |

## Viewer

- `getUserMedia` gives both. It needs HTTPS. The QR code scanner uses it already for the camera.
- Video: H.264 with WebCodecs.
- Sound: older iOS Safari versions possibly have no WebCodecs audio encoder. A simple alternative is PCM (48 kHz, 16 bit, mono: about 0.8 Mbps).
- On an iPhone, the camera stops when the screen locks or the app goes to the background. The microphone possibly stops too.

## Risks

- **Delay:** sound and picture go to the Mac first, then to the meeting.
- **Echo:** the microphone hears the meeting from the speaker of the device. Browsers have echo cancellation, but its quality here is not known. Headphones prevent the problem.
- **Bandwidth:** the camera shares the connection with input and other data. Start with a limit of 720p and about 1.5 Mbps.
- **Privacy:** off by default, started by the user each time, with a sign that stays visible while it is on.

## Alternative without code

Join the meeting on the phone for sound and camera, and use the Mac only to share its screen. Delay and sound are better.

## If work starts

1. Make only the microphone, with BlackHole. Measure delay and echo on a real iPhone.
2. Continue with the camera only if the result is good and there is a paid Apple Developer account.
3. Change `spec/protocol.md` (new messages from the viewer) and `spec/security.md` first.
