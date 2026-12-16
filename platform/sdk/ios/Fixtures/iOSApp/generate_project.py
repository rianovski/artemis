#!/usr/bin/env python3
"""Deterministic dependency-free Xcode fixture project generator."""
from pathlib import Path
root = Path(__file__).resolve().parent
project = root / 'ArtemisRUMFixture.xcodeproj'
objects = {
'A00000000000000000000001': 'isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = App.swift; sourceTree = "<group>";',
'A00000000000000000000002': 'isa = PBXFileReference; lastKnownFileType = sourcecode.swift; path = UITests.swift; sourceTree = "<group>";',
'A00000000000000000000003': 'isa = PBXFileReference; explicitFileType = wrapper.application; path = ArtemisRUMFixture.app; sourceTree = BUILT_PRODUCTS_DIR;',
'A00000000000000000000004': 'isa = PBXFileReference; explicitFileType = wrapper.cfbundle; path = ArtemisRUMFixtureUITests.xctest; sourceTree = BUILT_PRODUCTS_DIR;',
'B00000000000000000000001': 'isa = PBXBuildFile; fileRef = A00000000000000000000001;',
'B00000000000000000000002': 'isa = PBXBuildFile; fileRef = A00000000000000000000002;',
'B00000000000000000000003': 'isa = PBXBuildFile; productRef = E00000000000000000000002;',
'C00000000000000000000001': 'isa = PBXSourcesBuildPhase; buildActionMask = 2147483647; files = (B00000000000000000000001,); runOnlyForDeploymentPostprocessing = 0;',
'C00000000000000000000002': 'isa = PBXSourcesBuildPhase; buildActionMask = 2147483647; files = (B00000000000000000000002,); runOnlyForDeploymentPostprocessing = 0;',
'C00000000000000000000003': 'isa = PBXFrameworksBuildPhase; buildActionMask = 2147483647; files = (B00000000000000000000003,); runOnlyForDeploymentPostprocessing = 0;',
'C00000000000000000000004': 'isa = PBXFrameworksBuildPhase; buildActionMask = 2147483647; files = (); runOnlyForDeploymentPostprocessing = 0;',
'C00000000000000000000005': 'isa = PBXResourcesBuildPhase; buildActionMask = 2147483647; files = (); runOnlyForDeploymentPostprocessing = 0;',
'C00000000000000000000006': 'isa = PBXResourcesBuildPhase; buildActionMask = 2147483647; files = (); runOnlyForDeploymentPostprocessing = 0;',
'D00000000000000000000001': 'isa = PBXGroup; children = (A00000000000000000000001,A00000000000000000000002,D00000000000000000000002,); sourceTree = "<group>";',
'D00000000000000000000002': 'isa = PBXGroup; children = (A00000000000000000000003,A00000000000000000000004,); name = Products; sourceTree = "<group>";',
'E00000000000000000000001': 'isa = XCLocalSwiftPackageReference; relativePath = "../..";',
'E00000000000000000000002': 'isa = XCSwiftPackageProductDependency; package = E00000000000000000000001; productName = ArtemisRUM;',
'F00000000000000000000001': 'isa = PBXNativeTarget; buildConfigurationList = F00000000000000000000011; buildPhases = (C00000000000000000000001,C00000000000000000000003,C00000000000000000000005,); buildRules = (); dependencies = (); name = ArtemisRUMFixture; packageProductDependencies = (E00000000000000000000002,); productName = ArtemisRUMFixture; productReference = A00000000000000000000003; productType = "com.apple.product-type.application";',
'F00000000000000000000002': 'isa = PBXNativeTarget; buildConfigurationList = F00000000000000000000012; buildPhases = (C00000000000000000000002,C00000000000000000000004,C00000000000000000000006,); buildRules = (); dependencies = (F00000000000000000000004,); name = ArtemisRUMFixtureUITests; productName = ArtemisRUMFixtureUITests; productReference = A00000000000000000000004; productType = "com.apple.product-type.bundle.ui-testing";',
'F00000000000000000000003': 'isa = PBXContainerItemProxy; containerPortal = F00000000000000000000010; proxyType = 1; remoteGlobalIDString = F00000000000000000000001; remoteInfo = ArtemisRUMFixture;',
'F00000000000000000000004': 'isa = PBXTargetDependency; target = F00000000000000000000001; targetProxy = F00000000000000000000003;',
'F00000000000000000000010': 'isa = PBXProject; attributes = {LastUpgradeCheck = 2610; TargetAttributes = {F00000000000000000000002 = {TestTargetID = F00000000000000000000001;};};}; buildConfigurationList = F00000000000000000000013; compatibilityVersion = "Xcode 15.0"; developmentRegion = en; hasScannedForEncodings = 0; knownRegions = (en,Base,); mainGroup = D00000000000000000000001; packageReferences = (E00000000000000000000001,); productRefGroup = D00000000000000000000002; projectDirPath = ""; projectRoot = ""; targets = (F00000000000000000000001,F00000000000000000000002,);',
}
base = 'IPHONEOS_DEPLOYMENT_TARGET = 15.0; SDKROOT = iphoneos; ONLY_ACTIVE_ARCH = YES; SWIFT_VERSION = 5.0; CLANG_ENABLE_MODULES = YES; SWIFT_ENABLE_EXPLICIT_MODULES = NO; CODE_SIGN_STYLE = Automatic; TARGETED_DEVICE_FAMILY = "1,2"; GENERATE_INFOPLIST_FILE = YES;'
for index, target, extra in [(11, 'ArtemisRUMFixture', 'PRODUCT_BUNDLE_IDENTIFIER = com.artemis.rumfixture; INFOPLIST_KEY_UILaunchScreen_Generation = YES; INFOPLIST_KEY_UIApplicationSceneManifest_Generation = NO;'), (12, 'ArtemisRUMFixtureUITests', 'PRODUCT_BUNDLE_IDENTIFIER = com.artemis.rumfixture.uitests; TEST_TARGET_NAME = ArtemisRUMFixture;'), (13, '', 'ENABLE_TESTABILITY = YES; DEBUG_INFORMATION_FORMAT = dwarf;')]:
    configs = []
    for delta, name in [(20, 'Debug'), (30, 'Release')]:
        key = f'F000000000000000000000{index+delta:02d}'
        objects[key] = f'isa = XCBuildConfiguration; buildSettings = {{{base} {extra} PRODUCT_NAME = "$(TARGET_NAME)"; }}; name = {name};'
        configs.append(key)
    objects[f'F000000000000000000000{index:02d}'] = f'isa = XCConfigurationList; buildConfigurations = ({",".join(configs)},); defaultConfigurationIsVisible = 0; defaultConfigurationName = Release;'
project.mkdir(exist_ok=True)
(project / 'project.pbxproj').write_text('// !$*UTF8*$!\n{archiveVersion = 1; classes = {}; objectVersion = 60; objects = {\n' + '\n'.join(f'{key} = {{{value}}};' for key,value in objects.items()) + '\n}; rootObject = F00000000000000000000010;}\n')
schemes = project / 'xcshareddata' / 'xcschemes'; schemes.mkdir(parents=True, exist_ok=True)
def reference(target, product, name):
    return f'<BuildableReference BuildableIdentifier="primary" BlueprintIdentifier="{target}" BuildableName="{product}" BlueprintName="{name}" ReferencedContainer="container:ArtemisRUMFixture.xcodeproj"/>'
app = reference('F00000000000000000000001', 'ArtemisRUMFixture.app', 'ArtemisRUMFixture')
test = reference('F00000000000000000000002', 'ArtemisRUMFixtureUITests.xctest', 'ArtemisRUMFixtureUITests')
(schemes / 'ArtemisRUMFixture.xcscheme').write_text(f'''<?xml version="1.0" encoding="UTF-8"?>
<Scheme LastUpgradeVersion="2610" version="1.3"><BuildAction parallelizeBuildables="YES" buildImplicitDependencies="YES"><BuildActionEntries><BuildActionEntry buildForTesting="YES" buildForRunning="YES" buildForProfiling="YES" buildForArchiving="YES" buildForAnalyzing="YES">{app}</BuildActionEntry><BuildActionEntry buildForTesting="YES" buildForRunning="NO" buildForProfiling="NO" buildForArchiving="NO" buildForAnalyzing="YES">{test}</BuildActionEntry></BuildActionEntries></BuildAction><TestAction buildConfiguration="Debug" selectedDebuggerIdentifier="Xcode.DebuggerFoundation.Debugger.LLDB" selectedLauncherIdentifier="Xcode.IDEFoundation.Launcher.LLDB" shouldUseLaunchSchemeArgsEnv="YES"><Testables><TestableReference skipped="NO">{test}</TestableReference></Testables></TestAction><LaunchAction buildConfiguration="Debug" selectedDebuggerIdentifier="Xcode.DebuggerFoundation.Debugger.LLDB" selectedLauncherIdentifier="Xcode.IDEFoundation.Launcher.LLDB" launchStyle="0" useCustomWorkingDirectory="NO" ignoresPersistentStateOnLaunch="NO" debugDocumentVersioning="YES" allowLocationSimulation="YES"><BuildableProductRunnable runnableDebuggingMode="0">{app}</BuildableProductRunnable></LaunchAction><ProfileAction buildConfiguration="Release" shouldUseLaunchSchemeArgsEnv="YES" savedToolIdentifier="" useCustomWorkingDirectory="NO" debugDocumentVersioning="YES"><BuildableProductRunnable runnableDebuggingMode="0">{app}</BuildableProductRunnable></ProfileAction><AnalyzeAction buildConfiguration="Debug"/><ArchiveAction buildConfiguration="Release" revealArchiveInOrganizer="YES"/></Scheme>''')
