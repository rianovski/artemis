const path = require('path');
const {getDefaultConfig,mergeConfig}=require('@react-native/metro-config');
module.exports=mergeConfig(getDefaultConfig(__dirname),{
  watchFolders:[path.resolve(__dirname,'..')],
  resolver:{disableHierarchicalLookup:true,nodeModulesPaths:[path.resolve(__dirname,'node_modules')],extraNodeModules:{react:path.resolve(__dirname,'node_modules/react'),'react-native':path.resolve(__dirname,'node_modules/react-native')}}
});
