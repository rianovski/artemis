plugins { application }
java { toolchain { languageVersion = JavaLanguageVersion.of(17) } }
dependencies { implementation(project(":core")); implementation(project(":okhttp")); implementation("com.squareup.okhttp3:okhttp:4.12.0") }
application { mainClass = "io.artemis.rum.fixture.CollectorFixture" }
