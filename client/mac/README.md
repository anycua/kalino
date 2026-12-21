# kalino-agent for macOS

The part of Kalino that sees a Mac's screen and works its mouse and keys. `uv tool install kalino` brings it already
built, and `uv tool install .` in a checkout compiles it with Swift; either way `kalino` starts it.

To work on it:

```bash
cd client/mac
swift build -c release      # .build/release/kalino-agent
```

The first `kalino` asks for Screen Recording, Accessibility, Input Monitoring and Microphone.
