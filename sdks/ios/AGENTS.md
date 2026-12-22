# AGENTS.md: Apple SDK

The Swift SDK for iOS, macOS, tvOS and Mac Catalyst. See also [sdks/AGENTS.md](../AGENTS.md).

- `Sources/VakaNative` is the C crash handler (signals and `NSException`). `Sources/Vaka` is the
  Swift API.
- The root `Package.swift` exposes this package to Swift Package Manager. Keep it in sync with
  `sdks/ios/Package.swift`.
- You can run `swift test` on Linux with Swift 6. The crash handler uses ELF build ids there.
  CI also builds for iOS, the iOS Simulator, tvOS, Mac Catalyst and app extensions on macOS.
- tvOS does not allow `sigaltstack` and `fork`. Code that uses them must check the platform.
- Use only extension-safe API. CI builds with `APPLICATION_EXTENSION_API_ONLY=YES`.
- Document changes in `docs/sdk-ios.md` and `docs/install/ios.md`.
