plugins {
    id("com.android.application")
}

android {
    namespace = "com.vaultnotes.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "com.vaultnotes.app"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "1.0.0"

        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
            val abiOverride = providers.gradleProperty("vaultnotes.abis").orNull
            if (!abiOverride.isNullOrBlank()) {
                val abis = abiOverride.split(",").map { it.trim() }.filter { it.isNotEmpty() }
                if (abis.isNotEmpty()) {
                    abiFilters.clear()
                    abiFilters += abis
                }
            }
        }
    }

    val releaseKeystorePath = System.getenv("VAULTNOTES_KEYSTORE_PATH")
    if (!releaseKeystorePath.isNullOrBlank()) {
        signingConfigs {
            create("release") {
                storeFile = file(releaseKeystorePath)
                storePassword = System.getenv("VAULTNOTES_KEYSTORE_PASSWORD") ?: ""
                keyAlias = System.getenv("VAULTNOTES_KEY_ALIAS") ?: ""
                keyPassword = System.getenv("VAULTNOTES_KEY_PASSWORD") ?: ""
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro"
            )
            if (!releaseKeystorePath.isNullOrBlank()) {
                signingConfig = signingConfigs.getByName("release")
            }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    packaging {
        jniLibs {
            useLegacyPackaging = false
        }
    }
}
