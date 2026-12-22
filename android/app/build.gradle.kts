import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Optional
import org.gradle.api.tasks.OutputDirectory
import org.gradle.api.tasks.PathSensitive
import org.gradle.api.tasks.PathSensitivity
import org.gradle.api.tasks.TaskAction

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

abstract class CopyVelaLicenseAssetsTask : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val licenseFiles: ConfigurableFileCollection

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun copyLicenses() {
        val targetDir = outputDir.get().asFile.resolve("licenses")
        targetDir.mkdirs()
        licenseFiles.files.forEach { src ->
            require(src.isFile && src.length() > 0L) {
                "Required Vela license/source file missing or empty: ${src.absolutePath}"
            }
            src.copyTo(targetDir.resolve(src.name), overwrite = true)
        }
    }
}

abstract class CheckNativeLibFreshnessTask : DefaultTask() {
    @get:InputFiles
    @get:Optional
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val rustSources: ConfigurableFileCollection

    @get:Input
    abstract val strictFailure: Property<Boolean>

    @get:Optional
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val nativeLibFile: RegularFileProperty

    @TaskAction
    fun checkFreshness() {
        val soFile = nativeLibFile.orNull?.asFile
        if (soFile == null || !soFile.isFile) {
            val msg = "[Vela] WARNING: Native library ${soFile?.path ?: "<unset>"} not found. " +
                "Run scripts/build-rust-android.sh before installing the APK."
            if (strictFailure.getOrElse(false)) {
                throw GradleException(msg)
            } else {
                logger.warn(msg)
            }
            return
        }
        val soMtime = soFile.lastModified()
        val newestRust = rustSources.files
            .filter { it.isFile && it.extension == "rs" }
            .maxByOrNull { it.lastModified() }
            ?: return
        if (newestRust.lastModified() > soMtime) {
            val msg = buildString {
                appendLine("[Vela] WARNING: Prebuilt arm64-v8a/libvela_ffi.so is STALE!")
                appendLine("  Newer Rust source : ${newestRust.path} (mtime=${newestRust.lastModified()})")
                appendLine("  Prebuilt .so      : ${soFile.path} (mtime=$soMtime)")
                append("  Rebuild with cargo-ndk (e.g. cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs build --release -p vela-ffi).")
            }
            if (strictFailure.getOrElse(false)) {
                throw GradleException(msg)
            } else {
                logger.warn(msg)
            }
        }
    }
}

android {
    namespace = "app.vela.android"
    compileSdk = 36

    defaultConfig {
        applicationId = "app.vela.android"
        minSdk = 29
        targetSdk = 36
        versionCode = 45
        versionName = "0.8.4"

        ((project.findProperty("VELA_VERSION_CODE") as String?)?.takeIf { it.isNotBlank() }
            ?: System.getenv("VELA_VERSION_CODE")?.takeIf { it.isNotBlank() })
            ?.toIntOrNull()
            ?.takeIf { it > 0 }
            ?.let { versionCode = it }

        ((project.findProperty("VELA_VERSION_NAME") as String?)?.takeIf { it.isNotBlank() }
            ?: System.getenv("VELA_VERSION_NAME")?.takeIf { it.isNotBlank() })
            ?.let { versionName = it }

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    val releaseKeystorePath = System.getenv("VELA_KEYSTORE_PATH")?.takeIf { it.isNotBlank() }
    val releaseKeystorePassword = System.getenv("VELA_KEYSTORE_PASSWORD")?.takeIf { it.isNotBlank() }
    val releaseKeyAlias = System.getenv("VELA_KEY_ALIAS")?.takeIf { it.isNotBlank() }
    val releaseKeyPassword = System.getenv("VELA_KEY_PASSWORD")?.takeIf { it.isNotBlank() }
    val hasReleaseSigning = releaseKeystorePath != null &&
        releaseKeystorePassword != null &&
        releaseKeyAlias != null &&
        releaseKeyPassword != null &&
        file(releaseKeystorePath).isFile

    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = file(releaseKeystorePath!!)
                storePassword = releaseKeystorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            }
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
        }
        debug {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
        allWarningsAsErrors = true
    }
    lint {
        abortOnError = true
    }
    buildFeatures {
        compose = true
        buildConfig = true
    }
    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }
    testOptions {
        unitTests.isIncludeAndroidResources = true
        unitTests.all {
            // Route Robolectric's runtime android-all-instrumented JAR fetch through Google's
            // Maven Central mirror to avoid intermittent HTTP 429 rate limits on GitHub runners.
            it.systemProperty(
                "robolectric.dependency.repo.url",
                "https://maven-central.storage-download.googleapis.com/maven2/"
            )
            it.systemProperty("robolectric.dependency.repo.id", "google-maven-central")
        }
    }
}

androidComponents {
    onVariants { variant ->
        val capName = variant.name.replaceFirstChar { it.uppercaseChar() }
        val licenseTask = tasks.register<CopyVelaLicenseAssetsTask>("generate${capName}VelaLicenseAssets") {
            val repoRoot = rootProject.projectDir.parentFile
            licenseFiles.from(
                repoRoot.resolve("LICENSE"),
                repoRoot.resolve("LICENSE-MIT"),
                repoRoot.resolve("THIRD_PARTY.md"),
                repoRoot.resolve("SOURCE.md"),
            )
        }
        variant.sources.assets?.addGeneratedSourceDirectory(
            licenseTask,
            CopyVelaLicenseAssetsTask::outputDir,
        )
    }
}

val checkNativeLibFreshness = tasks.register<CheckNativeLibFreshnessTask>("checkNativeLibFreshness") {
    val repoRoot = rootProject.projectDir.parentFile
    rustSources.from(
        fileTree(repoRoot.resolve("core/vela-protocol/src")) { include("**/*.rs") },
        fileTree(repoRoot.resolve("core/vela-ffi/src")) { include("**/*.rs") },
    )
    nativeLibFile.set(layout.projectDirectory.file("src/main/jniLibs/arm64-v8a/libvela_ffi.so"))
    strictFailure.set(
        (project.findProperty("VELA_STRICT_NATIVE_FRESHNESS") as String?)
            ?.equals("true", ignoreCase = true) == true
    )
}

tasks.matching { it.name == "assembleDebug" || it.name == "assembleRelease" }.configureEach {
    dependsOn(checkNativeLibFreshness)
}

dependencies {
    val composeBom = platform("androidx.compose:compose-bom:2025.02.00")
    implementation(composeBom)
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity-compose:1.10.1")
    implementation("androidx.fragment:fragment-ktx:1.8.5")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.profileinstaller:profileinstaller:1.4.1")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.material3:material3")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.9.0")
    implementation("com.google.zxing:core:3.5.3")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303")
    testImplementation("org.robolectric:robolectric:4.14.1")
    testImplementation("androidx.test:core:1.6.1")
}
