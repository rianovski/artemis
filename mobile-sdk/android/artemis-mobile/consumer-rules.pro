# Artemis Mobile names screens and actions from class names it reads at runtime.
-keep class com.example.artemis.mobile.** { *; }
-dontwarn io.opentelemetry.**
-dontwarn com.google.auto.value.**
# The replay reads React Native's background and border drawables by name (replay/ReactNative.kt).
-keepclassmembers,allowoptimization class com.facebook.react.uimanager.drawable.** { *; }
-keepclassmembers,allowoptimization class com.facebook.react.uimanager.style.** { *; }
-keepclassmembers,allowoptimization class com.facebook.react.uimanager.Spacing { *; }
-keepnames class com.facebook.react.uimanager.drawable.**
-dontwarn com.facebook.react.**
