import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.InputFiles
import org.gradle.api.tasks.Internal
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
    abstract val cargoInputs: ConfigurableFileCollection

    @get:Input
    abstract val strictFailure: Property<Boolean>

    @get:Input
    abstract val targetAbis: ListProperty<String>

    @get:Internal
    abstract val jniLibsDir: DirectoryProperty

    @TaskAction
    fun checkFreshness() {
        val abis = targetAbis.get()
        val baseDir = jniLibsDir.get().asFile
        val newestInput = cargoInputs.files.filter { it.isFile }.maxByOrNull { it.lastModified() }
        val problems = mutableListOf<String>()
        for (abi in abis) {
            val soFile = baseDir.resolve("$abi/libvela_ffi.so")
            when {
                !soFile.isFile || soFile.length() == 0L ->
                    problems.add("Missing or empty Android JNI library: ${soFile.path}")
                newestInput != null && newestInput.lastModified() > soFile.lastModified() ->
                    problems.add("Stale Android JNI library: ${soFile.path}; newer Cargo input: ${newestInput.path}")
            }
        }
        if (problems.isEmpty()) return

        val abiList = abis.joinToString(",")
        val rebuildCmd = if (abis == listOf("arm64-v8a")) {
            "scripts/build-rust-android.sh"
        } else {
            "VELA_ANDROID_ABIS=$abiList scripts/build-rust-android.sh"
        }
        val message = "${problems.joinToString("; ")}. Run $rebuildCmd to rebuild it."
        if (strictFailure.get()) {
            throw GradleException(message)
        }
        logger.warn(message)
    }
}

val supportedAndroidAbis = setOf("arm64-v8a", "armeabi-v7a")
val rawAndroidAbiSpec = ((project.findProperty("VELA_ANDROID_ABI") as String?)?.takeIf { it.isNotBlank() }
    ?: System.getenv("VELA_ANDROID_ABI")?.takeIf { it.isNotBlank() }
    ?: "arm64-v8a")
val activeAndroidAbis = rawAndroidAbiSpec
    .split(',', ' ', ';')
    .map { it.trim() }
    .filter { it.isNotEmpty() }
    .distinct()
    .also { abis ->
        if (abis.isEmpty()) {
            throw GradleException("VELA_ANDROID_ABI must specify at least one ABI (${supportedAndroidAbis.joinToString(", ")})")
        }
        val unsupported = abis.filterNot { it in supportedAndroidAbis }
        if (unsupported.isNotEmpty()) {
            throw GradleException(
                "Unsupported VELA_ANDROID_ABI value(s): ${unsupported.joinToString(", ")}. " +
                    "Supported ABIs: ${supportedAndroidAbis.joinToString(", ")}"
            )
        }
    }

android {
    namespace = "app.vela.android"
    compileSdk = 36

    defaultConfig {
        applicationId = "app.vela.android"
        minSdk = 28
        targetSdk = 36
        versionCode = 71
        versionName = "0.9.1-rc.1"

        ((project.findProperty("VELA_VERSION_CODE") as String?)?.takeIf { it.isNotBlank() }
            ?: System.getenv("VELA_VERSION_CODE")?.takeIf { it.isNotBlank() })
            ?.toIntOrNull()
            ?.takeIf { it > 0 }
            ?.let { versionCode = it }

        ((project.findProperty("VELA_VERSION_NAME") as String?)?.takeIf { it.isNotBlank() }
            ?: System.getenv("VELA_VERSION_NAME")?.takeIf { it.isNotBlank() })
            ?.let { versionName = it }

        ndk {
            abiFilters += activeAndroidAbis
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
        // TODO(agp-upgrade): Re-enable once AGP >= 8.9 / Compose BOM aligns lint JARs
        // (upstream bug: https://issuetracker.google.com/issues/382192252 —
        // `NoClassDefFoundError: androidx/compose/lint/Names$Ui$Layout` inside
        // `ModifierDeclarationDetector` on any `Modifier.*` extension function).
        disable += setOf(
            "ModifierFactoryExtensionFunction",
            "ModifierFactoryReturnType",
            "ModifierFactoryUnreferencedReceiver"
        )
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
    val core = repoRoot.resolve("core")
    cargoInputs.from(
        core.resolve("Cargo.toml"),
        core.resolve("Cargo.lock"),
        repoRoot.resolve("scripts/build-rust-android.sh"),
        fileTree(repoRoot) { include(".cargo/config", ".cargo/config.toml", "rust-toolchain", "rust-toolchain.toml") },
        fileTree(core) { include(".cargo/config", ".cargo/config.toml") },
    )
    // Local Cargo dependencies of the Android vela-ffi build, excluding the standalone CLI.
    listOf("vela-domain", "vela-ffi", "vela-protocol", "vela-rfb", "vela-transport").forEach { crate ->
        cargoInputs.from(fileTree(core.resolve(crate)) { include("Cargo.toml", "build.rs", "src/**", "include/**") })
    }
    targetAbis.set(activeAndroidAbis)
    jniLibsDir.set(layout.projectDirectory.dir("src/main/jniLibs"))
    strictFailure.set(
        (project.findProperty("VELA_STRICT_NATIVE_FRESHNESS") as String?)
            ?.equals("true", ignoreCase = true) == true
    )
}

tasks.matching { it.name == "mergeDebugJniLibFolders" || it.name == "mergeReleaseJniLibFolders" }.configureEach {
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
