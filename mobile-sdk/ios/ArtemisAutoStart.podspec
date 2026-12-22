Pod::Spec.new do |s|
  s.name         = 'ArtemisAutoStart'
  s.version      = '0.6.0'
  s.summary      = 'Starts ArtemisMobile from Info.plist when the app loads (part of ArtemisMobile).'
  s.homepage     = 'https://console.example.com'
  s.license      = { :type => 'Proprietary', :text => 'Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. Use requires written permission.' }
  s.author       = 'Artemis'
  s.source       = { :git => 'https://sdk.example.com/ios/artemis-mobile-ios.git', :tag => s.version.to_s }
  s.platform     = :ios, '13.0'
  s.source_files = 'Sources/ArtemisAutoStart/**/*.{c,h}', 'CocoaPods/ArtemisAutoStartLoader.m'
  s.public_header_files = 'Sources/ArtemisAutoStart/include/*.h'
  # ArtemisMobile's Swift imports this pod as a module.
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
end
