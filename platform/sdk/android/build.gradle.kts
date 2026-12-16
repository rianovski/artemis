plugins {
    kotlin("jvm") version "2.2.21" apply false
    kotlin("android") version "2.2.21" apply false
    id("com.android.library") version "8.11.0" apply false
    id("com.android.application") version "8.11.0" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.2.21" apply false
}
allprojects { group = "io.artemis"; version = "0.1.0-dev" }
