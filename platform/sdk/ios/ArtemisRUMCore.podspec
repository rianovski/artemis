Pod::Spec.new do |s|
  s.name = 'ArtemisRUMCore'
  s.module_name = 'ArtemisRUM'
  s.version = '0.1.0-dev'
  s.summary = 'Artemis native RUM actor shared by language bridges'
  s.homepage = 'https://localhost/artemis-local-development'
  s.license = { :type => 'Proprietary', :text => 'Copyright (c) 2026 Moh. Ferian Fakhrul Zain. All rights reserved. Use requires written permission.' }
  s.author = 'Artemis repository owners'
  s.source = { :git => "file://#{File.expand_path('../..', __dir__)}" }
  s.platform = :ios, '15.0'
  s.swift_version = '6.0'
  s.source_files = 'Sources/ArtemisRUM/**/*.swift'
end
