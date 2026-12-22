require 'json'
package = JSON.parse(File.read(File.join(__dir__, 'package.json')))
Pod::Spec.new do |s|
  s.name = 'ArtemisRUMReactNative'
  s.version = package['version']
  s.summary = 'Consent-gated React Native adapter for an authoritative native Artemis RUM client'
  s.homepage = 'https://localhost/artemis-local-development'
  s.license = { :type => 'Proprietary', :text => 'Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. Use requires written permission.' }
  s.author = 'Artemis repository owners'
  s.source = { :git => "file://#{File.expand_path('../..', __dir__)}" }
  s.platform = :ios, '15.1'
  s.swift_version = '6.0'
  s.source_files = 'ios/**/*.{h,mm,swift}'
  s.private_header_files = 'ios/ARTMReactNativeModule.h'
  s.dependency 'ArtemisRUMCore', '= 0.1.0-dev'
  install_modules_dependencies(s)
end
