import java.io.FileInputStream
import java.nio.charset.StandardCharsets
import java.util.Base64
import java.util.Properties
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.provider.Property
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.TaskAction
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

abstract class VerifyReleaseSigningTask : DefaultTask() {
    @get:Input
    abstract val signingValid: Property<Boolean>

    @get:Input
    abstract val diagnosticMessage: Property<String>

    @TaskAction
    fun verify() {
        if (!signingValid.get()) {
            throw GradleException(diagnosticMessage.get())
        }
    }
}

fun envTrimmedOrNull(name: String): String? =
    providers.environmentVariable(name).orNull?.trim()?.takeIf { it.isNotEmpty() }

fun envSecretOrNull(name: String): String? =
    providers.environmentVariable(name).orNull?.takeIf { it.isNotEmpty() }

fun requiresReleaseOrProfileSigning(taskLeafLower: String): Boolean {
    if (taskLeafLower.startsWith("clean") ||
        taskLeafLower.contains("unittest") ||
        taskLeafLower.startsWith("lint")
    ) {
        return false
    }
    if (!taskLeafLower.contains("release") && !taskLeafLower.contains("profile")) {
        return false
    }
    return taskLeafLower.startsWith("assemble") ||
        taskLeafLower.startsWith("bundle") ||
        taskLeafLower.startsWith("package") ||
        taskLeafLower.startsWith("sign") ||
        taskLeafLower.startsWith("validatesigning") ||
        taskLeafLower.startsWith("publish") ||
        taskLeafLower.startsWith("install")
}

val requestedTasks = gradle.startParameter.taskNames
val isPureNonSigningInvocation = requestedTasks.isNotEmpty() && requestedTasks.all { taskName ->
    val lower = taskName.lowercase()
    val leaf = lower.substringAfterLast(':')
    leaf.startsWith("clean") ||
        leaf == "tasks" ||
        leaf == "help" ||
        leaf == "projects" ||
        leaf == "dependencies" ||
        leaf.contains("unittest") ||
        leaf.startsWith("lint") ||
        (lower.contains("debug") && !requiresReleaseOrProfileSigning(leaf))
}
val isDirectReleaseOrProfileSigningRequest = requestedTasks.any { taskName ->
    val leaf = taskName.substringAfterLast(':').lowercase()
    requiresReleaseOrProfileSigning(leaf)
}

val userHomePath = envTrimmedOrNull("USERPROFILE") ?: System.getProperty("user.home") ?: ""
val signingDir = envTrimmedOrNull("PURECLOUD_SIGNING_DIR")?.let { File(it) }
    ?: File(userHomePath, ".purecloud-release")
val keyPropsFile = File(signingDir, "key.properties")
val dpapiFile = File(signingDir, "credentials.dpapi")

val keyProps = Properties()
if (keyPropsFile.isFile) {
    FileInputStream(keyPropsFile).use { keyProps.load(it) }
}
fun propTrimmedOrNull(key: String): String? = keyProps.getProperty(key)?.trim()?.takeIf { it.isNotEmpty() }
fun propSecretOrNull(key: String): String? = keyProps.getProperty(key)?.takeIf { it.isNotEmpty() }

val explicitStorePass = envSecretOrNull("PURECLOUD_KEYSTORE_PASSWORD") ?: propSecretOrNull("storePassword")
val explicitKeyPass = envSecretOrNull("PURECLOUD_KEY_PASSWORD") ?: propSecretOrNull("keyPassword")

var dpapiStorePass: String? = null
var dpapiKeyPass: String? = null
if (!isPureNonSigningInvocation &&
    (explicitStorePass == null || explicitKeyPass == null) &&
    dpapiFile.isFile &&
    System.getProperty("os.name").lowercase().contains("win")
) {
    val execOut = providers.exec {
        isIgnoreExitValue = true
        environment("_PS_DPAPI_FILE", dpapiFile.absolutePath)
        commandLine(
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.Security; " +
                "\$raw = [System.IO.File]::ReadAllBytes(\$env:_PS_DPAPI_FILE); " +
                "\$dec = [System.Security.Cryptography.ProtectedData]::Unprotect(\$raw, \$null, [System.Security.Cryptography.DataProtectionScope]::CurrentUser); " +
                "\$obj = [System.Text.Encoding]::UTF8.GetString(\$dec) | ConvertFrom-Json; " +
                "Write-Output ('SP:' + [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes([string]\$obj.storePassword))); " +
                "Write-Output ('KP:' + [Convert]::ToBase64String([System.Text.Encoding]::UTF8.GetBytes([string]\$obj.keyPassword)))"
        )
    }
    if (execOut.result.get().exitValue == 0) {
        for (line in execOut.standardOutput.asText.get().lines().map { it.trim() }) {
            if (line.startsWith("SP:")) {
                val b64 = line.removePrefix("SP:")
                if (b64.isNotEmpty()) {
                    dpapiStorePass = String(Base64.getDecoder().decode(b64), StandardCharsets.UTF_8)
                }
            } else if (line.startsWith("KP:")) {
                val b64 = line.removePrefix("KP:")
                if (b64.isNotEmpty()) {
                    dpapiKeyPass = String(Base64.getDecoder().decode(b64), StandardCharsets.UTF_8)
                }
            }
        }
    }
}

val rawStorePath = envTrimmedOrNull("PURECLOUD_KEYSTORE_FILE") ?: propTrimmedOrNull("storeFile")
val resolvedStoreFile: File? = rawStorePath?.let { p ->
    val candidate = File(p)
    if (candidate.isAbsolute) candidate else File(signingDir, p)
}
val resolvedStorePassword = explicitStorePass ?: dpapiStorePass
val resolvedKeyAlias = envTrimmedOrNull("PURECLOUD_KEY_ALIAS") ?: propTrimmedOrNull("keyAlias")
val resolvedKeyPassword = explicitKeyPass ?: dpapiKeyPass ?: resolvedStorePassword

val missingItems = mutableListOf<String>()
if (resolvedStoreFile == null) {
    missingItems.add("storeFile (未设置 PURECLOUD_KEYSTORE_FILE 且未找到 ${keyPropsFile.absolutePath})")
} else if (!resolvedStoreFile.isFile) {
    missingItems.add("storeFile 指向的密钥库文件不存在: ${resolvedStoreFile.absolutePath}")
}
if (resolvedStorePassword.isNullOrEmpty()) missingItems.add("storePassword (未提供 PURECLOUD_KEYSTORE_PASSWORD 或有效 credentials.dpapi)")
if (resolvedKeyAlias.isNullOrEmpty()) missingItems.add("keyAlias (未提供 PURECLOUD_KEY_ALIAS 或 key.properties keyAlias)")
if (resolvedKeyPassword.isNullOrEmpty()) missingItems.add("keyPassword (未提供 PURECLOUD_KEY_PASSWORD 或有效 credentials.dpapi)")

val hasValidReleaseSigning = missingItems.isEmpty()
val signingErrorText =
    "[PureCloud Signing Gate] Release 构建缺少正式签名凭据，禁止回退 Debug 签名或生成未签名 APK。\n" +
        "缺失项: ${missingItems.joinToString("; ")}\n" +
        "请配置环境变量 (PURECLOUD_KEYSTORE_FILE / PURECLOUD_KEYSTORE_PASSWORD / PURECLOUD_KEY_ALIAS / PURECLOUD_KEY_PASSWORD) " +
        "或确认仓外目录 ${signingDir.absolutePath} 下的密钥与加密凭据完整。"

if (isDirectReleaseOrProfileSigningRequest && !hasValidReleaseSigning) {
    throw GradleException(signingErrorText)
}

val verifyReleaseSigning = tasks.register("verifyReleaseSigning", VerifyReleaseSigningTask::class.java) {
    signingValid.set(hasValidReleaseSigning)
    diagnosticMessage.set(signingErrorText)
}

tasks.configureEach {
    val taskLeaf = name.lowercase()
    if (name != "verifyReleaseSigning" && requiresReleaseOrProfileSigning(taskLeaf)) {
        dependsOn(verifyReleaseSigning)
    }
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

android {
    compileSdk = 36
    namespace = "com.cloudglass.app"
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.cloudglass.app"
        minSdk = 24
        targetSdk = 36
        val envVersionCode = envTrimmedOrNull("PURECLOUD_ANDROID_VERSION_CODE")?.toIntOrNull()
        val propVersionCode = (findProperty("purecloudVersionCode") as? String)?.trim()?.toIntOrNull()
        versionCode = envVersionCode
            ?: propVersionCode
            ?: tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
        ndk {
            abiFilters.add("arm64-v8a")
        }
    }
    androidResources {
        localeFilters += listOf("zh", "zh-rCN", "zh-rTW", "en")
    }
    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
        resources {
            excludes += setOf(
                "META-INF/LICENSE*",
                "META-INF/NOTICE*",
                "META-INF/AL2.0",
                "META-INF/LGPL2.1",
                "META-INF/*.kotlin_module",
                "DebugProbesKt.bin",
                "kotlin-tooling-metadata.json"
            )
        }
    }
    signingConfigs {
        create("releaseSign") {
            if (hasValidReleaseSigning && resolvedStoreFile != null) {
                storeFile = resolvedStoreFile
                storePassword = resolvedStorePassword
                keyAlias = resolvedKeyAlias
                keyPassword = resolvedKeyPassword
            }
            enableV1Signing = true
            enableV2Signing = true
            enableV3Signing = true
        }
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            // 强制绑定仓外正式签名配置；缺少凭据时立即报错阻断，严禁产出未签名 APK
            signingConfig = signingConfigs.getByName("releaseSign")
            isShrinkResources = true
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    // 原生内置全能视频播放内核：Media3 ExoPlayer (硬解 4K H.265/HEVC/H.264/AV1/VP9 + MKV/MP4/HLS) + Jellyfin FFmpeg 软解全音频(AC3/EAC3/DTS/FLAC/TrueHD)
    implementation("androidx.media3:media3-exoplayer:1.9.0")
    implementation("androidx.media3:media3-exoplayer-hls:1.9.0")
    implementation("androidx.media3:media3-ui:1.9.0")
    implementation("org.jellyfin.media3:media3-ffmpeg-decoder:1.9.0+1")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
