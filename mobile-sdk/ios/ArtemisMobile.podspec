Pod::Spec.new do |s|
  s.name          = 'ArtemisMobile'
  s.version       = '0.6.0'
  s.summary       = 'Artemis Mobile: sessions, screens, actions, network, crashes and replay for Artemis Insight.'
  s.homepage      = 'https://console.example.com'
  s.license       = { :type => 'Proprietary', :text => 'Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. Use requires written permission.' }
  s.author        = 'Artemis'
  s.source        = { :git => 'https://sdk.example.com/ios/artemis-mobile-ios.git', :tag => s.version.to_s }
  s.platform      = :ios, '13.0'
  s.swift_version = '5.9'
  s.source_files  = 'Sources/ArtemisMobile/**/*.swift'
  s.dependency 'ArtemisAutoStart', s.version.to_s
end
