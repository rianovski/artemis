pluginManagement { repositories { google(); mavenCentral(); gradlePluginPortal() } }
dependencyResolutionManagement { repositories { google(); mavenCentral() } }
rootProject.name = "artemis-rum-android"
include(":core", ":lifecycle", ":okhttp", ":collector-fixture", ":device-fixture")
