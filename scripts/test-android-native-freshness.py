#!/usr/bin/env python3
"""Exercise the actual Gradle JNI freshness task in an isolated project."""

from pathlib import Path
import os
import shutil
import subprocess
from tempfile import TemporaryDirectory


REPO = Path(__file__).resolve().parent.parent
GRADLE_FILES = (
    "gradlew",
    "gradle.properties",
    "settings.gradle.kts",
    "build.gradle.kts",
    "app/build.gradle.kts",
    "app/src/main/AndroidManifest.xml",
)


def run_check(
    android: Path,
    *,
    strict: bool,
    abi: str | None = None,
    message: str = "",
    fails: bool = False,
) -> None:
    cmd = [
        "./gradlew", "--max-workers=2", "--console=plain", ":app:checkNativeLibFreshness",
        f"-PVELA_STRICT_NATIVE_FRESHNESS={str(strict).lower()}",
    ]
    if abi is not None:
        cmd.append(f"-PVELA_ANDROID_ABI={abi}")
    result = subprocess.run(
        cmd,
        cwd=android,
        capture_output=True,
        text=True,
        timeout=120,
    )
    output = result.stdout + result.stderr
    if (result.returncode != 0) != fails or message not in output:
        raise AssertionError(output)


def main() -> None:
    temp_root = REPO / "android/.gradle"
    temp_root.mkdir(exist_ok=True)
    with TemporaryDirectory(prefix="vela-jni-freshness-", dir=temp_root) as tmp:
        root = Path(tmp)
        android = root / "android"
        for filename in GRADLE_FILES:
            destination = android / filename
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO / "android" / filename, destination)
        shutil.copytree(REPO / "android/gradle", android / "gradle")

        native = android / "app/src/main/jniLibs/arm64-v8a/libvela_ffi.so"
        native.parent.mkdir(parents=True)
        transport_source = root / "core/vela-transport/src/abr.rs"
        transport_source.parent.mkdir(parents=True)
        transport_source.write_text("// Previous transport input\n", encoding="utf-8")

        # The task checks timestamps and existence. This fixture never enters an APK.
        native.write_bytes(b"nonempty test fixture")
        os.utime(transport_source, (1_700_000_000, 1_700_000_000))
        os.utime(native, (1_700_000_001, 1_700_000_001))
        run_check(android, strict=True)

        transport_source.write_text("// Changed transport input\n", encoding="utf-8")
        os.utime(transport_source, (1_700_000_002, 1_700_000_002))
        run_check(android, strict=True, message="vela-transport/src/abr.rs", fails=True)

        native.write_bytes(b"")
        run_check(android, strict=True, message="Missing or empty Android JNI library", fails=True)
        native.unlink()
        run_check(android, strict=False, message="Missing or empty Android JNI library")
        run_check(android, strict=True, message="Missing or empty Android JNI library", fails=True)

        # Verify multi-ABI & armeabi-v7a freshness enforcement via -PVELA_ANDROID_ABI.
        native.write_bytes(b"fresh arm64 fixture")
        os.utime(native, (1_700_000_003, 1_700_000_003))
        run_check(android, strict=True, abi="arm64-v8a")
        run_check(
            android,
            strict=True,
            abi="armeabi-v7a",
            message="armeabi-v7a/libvela_ffi.so",
            fails=True,
        )
        run_check(
            android,
            strict=True,
            abi="arm64-v8a,armeabi-v7a",
            message="armeabi-v7a/libvela_ffi.so",
            fails=True,
        )

        armv7_native = android / "app/src/main/jniLibs/armeabi-v7a/libvela_ffi.so"
        armv7_native.parent.mkdir(parents=True)
        armv7_native.write_bytes(b"stale armv7 fixture")
        os.utime(armv7_native, (1_700_000_001, 1_700_000_001))
        run_check(
            android,
            strict=True,
            abi="arm64-v8a,armeabi-v7a",
            message="Stale Android JNI library",
            fails=True,
        )
        os.utime(armv7_native, (1_700_000_003, 1_700_000_003))
        run_check(android, strict=True, abi="armeabi-v7a")
        run_check(android, strict=True, abi="arm64-v8a,armeabi-v7a")
    print("[vela] Android JNI freshness regression passed.")


if __name__ == "__main__":
    main()
