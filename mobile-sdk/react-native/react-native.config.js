// Autolinking: the native module is found on its own; this names it explicitly so a
// Kotlin package class is never missed.
module.exports = {
  dependency: {
    platforms: {
      android: {
        packageImportPath: 'import com.example.artemis.reactnative.ArtemisMobileReactNativePackage;',
        packageInstance: 'new ArtemisMobileReactNativePackage()',
      },
    },
  },
};
