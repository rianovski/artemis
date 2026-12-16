plugins { kotlin("jvm"); `java-library` }
kotlin { jvmToolchain(17) }
dependencies { api(project(":core")); api("com.squareup.okhttp3:okhttp:4.12.0"); testImplementation(kotlin("test-junit")); testImplementation("com.squareup.okhttp3:mockwebserver:4.12.0"); testImplementation("com.squareup.okhttp3:okhttp-tls:4.12.0") }
