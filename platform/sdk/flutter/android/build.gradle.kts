group = "io.artemis.artemis_rum"
version = "0.1.0-dev"
plugins { id("com.android.library") }
android {
    namespace = "io.artemis.artemis_rum"
    compileSdk = 36
    ndkVersion = "27.1.12297006"
    defaultConfig { minSdk = 26 }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
dependencies { api(project(":artemis-rum-core")) }
kotlin { compilerOptions { jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17 } }
