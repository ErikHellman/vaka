# AGENTS.md: Android SDK

The Android SDK (`se.hellsoft.vaka:vaka-android`) and the Gradle plugin that uploads R8 and
ProGuard mappings. See also [sdks/AGENTS.md](../AGENTS.md).

- `vaka-android/`: the library. It includes a native (NDK) crash handler. Its desktop test is
  `vaka-android/src/test/cpp/run.sh`.
- `vaka-gradle-plugin/`: the plugin. Build it with `./gradlew -p vaka-gradle-plugin build`.
- `sample/`: a minified sample app. `./gradlew :sample:assembleRelease` checks that the plugin
  works with R8. Mapping upload is skipped when no token is set.
- Use Java 17.
- Document changes in `docs/sdk-android.md` and `docs/install/android.md`.
