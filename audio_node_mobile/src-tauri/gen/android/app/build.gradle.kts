import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

android {
    namespace = "com.parth.audionode"
    compileSdk = 35
    sourceSets {
        getByName("main") {
            jniLibs.srcDir("../../../safe-jni")
        }
    }
    packaging {
        jniLibs.pickFirsts.add("**/libc++_shared.so") // <--- ADD THIS LINE
    }
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "com.parth.audionode"
        minSdk = 24
        targetSdk = 36
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            signingConfig = signingConfigs.getByName("debug")
            isMinifyEnabled = true
            proguardFiles(
                *fileTree(".") { include("**/*.pro") }
                    .plus(getDefaultProguardFile("proguard-android-optimize.txt"))
                    .toList().toTypedArray()
            )
        }
    }
    kotlinOptions {
        jvmTarget = "1.8"
    }
    buildFeatures {
        buildConfig = true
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
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

// Permanent fix: patch Rust.kt before every compile to load c++_shared
// before the Rust .so, since oboe forces dynamic C++ linkage.
tasks.configureEach {
    if (name.contains("compile") && name.contains("Kotlin")) {
        doFirst {
            val rustKt = file("src/main/java/com/parth/audionode/generated/Rust.kt")
            if (rustKt.exists()) {
                val original = """System.loadLibrary("audio_node_mobile_lib")"""
                val patched  = """System.loadLibrary("c++_shared")
        System.loadLibrary("audio_node_mobile_lib")"""
                val content = rustKt.readText()
                if (!content.contains("c++_shared")) {
                    rustKt.writeText(content.replace(original, patched))
                }
            }
        }
    }
}

apply(from = "tauri.build.gradle.kts")