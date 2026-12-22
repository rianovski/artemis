// Artemis Mobile: RUM and session replay for Artemis Insight over
// OpenTelemetry (OTLP). Published as com.example.artemis:artemis-mobile to the
// Maven feed; apps take it from there, never as a copied module.
import org.jetbrains.kotlin.gradle.dsl.JvmTarget
import org.jetbrains.kotlin.gradle.dsl.KotlinVersion

plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
    `maven-publish`
}

val artemisVersion: String by project

android {
    namespace = "com.example.artemis.mobile"
    compileSdk = 36

    defaultConfig {
        minSdk = 23
        consumerProguardFiles("consumer-rules.pro")
        buildConfigField("String", "SDK_VERSION", "\"$artemisVersion\"")
    }
    buildFeatures { buildConfig = true }
    compileOptions {
        isCoreLibraryDesugaringEnabled = true
        sourceCompatibility = JavaVersion.VERSION_21
        targetCompatibility = JavaVersion.VERSION_21
    }
    testOptions { unitTests.isReturnDefaultValues = true }
    publishing {
        singleVariant("release") { withSourcesJar() }
    }
}

kotlin {
    // Apps compile with their own Kotlin (React Native 0.81 uses 2.1.20), and a compiler
    // reads metadata at most one version newer than itself: build for Kotlin 2.1 and
    // depend on its standard library, so the SDK does not raise the app's Kotlin.
    coreLibrariesVersion = "2.1.20"
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_21)
        languageVersion.set(KotlinVersion.KOTLIN_2_1)
        apiVersion.set(KotlinVersion.KOTLIN_2_1)
    }
}

val otel = "1.68.0"

dependencies {
    api("io.opentelemetry:opentelemetry-api:$otel")
    implementation("io.opentelemetry:opentelemetry-sdk:$otel")
    implementation("io.opentelemetry:opentelemetry-exporter-otlp-common:$otel")
    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.0.4")
    // Present in the apps that use them; never forced on an app that does not.
    compileOnly("com.squareup.okhttp3:okhttp:4.12.0")
    compileOnly("androidx.compose.ui:ui:1.9.0")
    compileOnly("androidx.fragment:fragment:1.8.5")
    testImplementation("junit:junit:4.13.2")
    testImplementation("com.squareup.okhttp3:okhttp:4.12.0")
    testImplementation("org.json:json:20240303")
}

publishing {
    publications {
        register<MavenPublication>("release") {
            groupId = "com.example.artemis"
            artifactId = "artemis-mobile"
            version = artemisVersion
            afterEvaluate { from(components["release"]) }
            pom {
                name.set("Artemis Mobile")
                description.set("RUM, crashes, ANRs and wireframe session replay for Artemis Insight")
            }
        }
    }
    repositories {
        maven {
            name = "lab"
            url = uri("https://maven.example.com/releases")
            credentials {
                // CI: the pipeline's System.AccessToken; locally: a PAT with Packaging (read & write).
                username = "artemis"
                password = providers.environmentVariable("ARTEMIS_FEED_TOKEN").orNull
            }
        }
    }
}
