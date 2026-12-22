Pod::Spec.new do |s|
  s.name = 'artemis_rum'
  s.version = '0.1.0-dev'
  s.summary = 'Flutter adapters sharing the native Artemis client'
  s.description = s.summary
  s.homepage = 'https://localhost/artemis-local-development'
  s.license = { :type => 'Proprietary', :text => 'Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. Use requires written permission.' }
  s.author = 'Artemis repository owners'
  s.source = { :path => '.' }
  s.source_files = 'artemis_rum/Sources/artemis_rum/**/*.swift'
  s.dependency 'Flutter'
  s.dependency 'ArtemisRUMCore'
  s.platform = :ios, '15.0'
  s.swift_version = '6.0'
end
