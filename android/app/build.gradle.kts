plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.virtualtablet"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.virtualtablet"
        minSdk = 30
        targetSdk = 35
        versionCode = 3
        versionName = "0.3.0-m3"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }
}
