require 'json'
package = JSON.parse(File.read(File.join(__dir__, 'package.json')))

Pod::Spec.new do |s|
  s.name          = 'ArtemisMobileReactNative'
  s.version       = package['version']
  s.summary       = package['description']
  s.homepage      = 'https://console.example.com'
  s.license       = { :type => 'Proprietary', :text => 'Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. Use requires written permission.' }
  s.author        = package['author']
  s.source        = { :git => 'https://sdk.example.com/react-native/artemis-mobile-react-native.git', :tag => s.version.to_s }
  s.platform      = :ios, '13.4'
  s.swift_version = '5.9'
  s.source_files  = 'ios/*.{m,swift}'
  # The SDK; its pods are not on trunk, so the app's Podfile names their git source.
  s.dependency 'ArtemisMobile', '~> 0.6.0'
  install_modules_dependencies(s)
end
