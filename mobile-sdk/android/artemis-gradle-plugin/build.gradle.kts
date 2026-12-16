// Gradle plugin com.example.artemis: an app installs Artemis Mobile with no code.
// It writes the app's configuration as resources the SDK reads at start, and
// rewrites OkHttpClient's constructor so every client reports its requests.
plugins {
    `java-gradle-plugin`
    `maven-publish`
}

val artemisVersion: String by project
group = "com.example.artemis"
version = artemisVersion

java {
    sourceCompatibility = JavaVersion.VERSION_17
    targetCompatibility = JavaVersion.VERSION_17
}

dependencies {
    compileOnly("com.android.tools.build:gradle-api:8.13.2")
    implementation("org.ow2.asm:asm:9.8")
    testImplementation("org.ow2.asm:asm:9.8")
    testImplementation("junit:junit:4.13.2")
    testImplementation("com.squareup.okhttp3:okhttp:4.12.0")
    testImplementation("org.jetbrains.kotlin:kotlin-stdlib:2.3.0") // the library's Kotlin, over okhttp's
}

gradlePlugin {
    plugins {
        register("artemis") {
            id = "com.example.artemis"
            implementationClass = "com.example.artemis.gradle.ArtemisPlugin"
            displayName = "Artemis Mobile"
            description = "Installs Artemis Mobile with no code: configuration and OkHttp requests"
        }
    }
}

publishing {
    repositories {
        maven {
            name = "lab"
            url = uri("https://maven.example.com/releases")
            credentials {
                username = "artemis"
                password = providers.environmentVariable("ARTEMIS_FEED_TOKEN").orNull
            }
        }
    }
}
