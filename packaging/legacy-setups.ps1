# Fetches the pinned setups of released versions for the update tests, checks
# their hashes and says where they are in BAREED_LEGACY_SETUP and the others.
# Needs GH_TOKEN and PLATFORM (windows-x64, macos-arm64 or linux-x64).
$ErrorActionPreference = 'Stop'
$releases = @{
  '0.6.10' = @{
    var = 'BAREED_LEGACY_SETUP_10'
    digests = @{
      'windows-x64' = 'a1495b0677f9715498269dbfb162486c4e94d56cddb03e5940ec7b848827e439'
      'macos-arm64' = 'ee25879883fe85095cab8e84aaa64142187dd41dc52d7f6eb74862e3b5d324c2'
      'linux-x64'   = 'd1ce5d1add7e31d3f533ef4753bc8bba92cc3103dff233d6471ecac1e17692c6'
    }
  }
  '0.6.33' = @{
    var = 'BAREED_LEGACY_SETUP'
    digests = @{
      'windows-x64' = '3d020f7cc433e96bc8466e6815f15bf50e134092de1a6cdbab0bdb437a81e61f'
      'macos-arm64' = '8e5d50c3d6d7ee24a43bb339fbf4ab419f17a369969ee3f6eb474622c0ce279a'
      'linux-x64'   = '99a0b7e96cad0d7dadc3da021549b09819c31d650319cbbbd40908e92a49a458'
    }
  }
  '0.6.34' = @{
    var = 'BAREED_LEGACY_SETUP_34'
    digests = @{
      'windows-x64' = 'd99fdc8617bc7ca9b9e04a9a26aba86fc5ecb2f5596db472c5767a63d3065352'
      'macos-arm64' = '662c903e0c959f042e3eac31aaa6129daa5408e92d4059fecf1c76aa0ded6375'
      'linux-x64'   = 'd43a911bd060c9e4b832ab7ef726c77b42f514ea3fb4119b9331c15ee182eae0'
    }
  }
  '0.6.57' = @{
    var = 'BAREED_LEGACY_SETUP_57'
    digests = @{
      'windows-x64' = 'e9ce8f35dc65e64ac001ebabfa39fe3567c2671fa500330e897134486c24c6ca'
      'macos-arm64' = 'ae32c65e218a0445f98a47a74f93f45d68ef545b387b92a6b5e69d6512e3150e'
      'linux-x64'   = 'd3a2e29dc307d9bebf32021006f37cbc9ec340b438993cff69314f43c907c719'
    }
  }
  '0.6.60' = @{
    var = 'BAREED_LEGACY_SETUP_60'
    digests = @{
      'windows-x64' = 'c7537eafb2456627ea56b1eee34b77b82456595512c1cf267e599e3e94ee0ccc'
      'macos-arm64' = 'e6feaee63da9030fef8207860ff963fdc28c49de7bf44a02947b1c4f55157c0f'
      'linux-x64'   = '6a58e47662fa2e0638a913e12be6ef7fd80c783677a1d8326380b7d7a2d35184'
    }
  }
  '0.6.61' = @{
    var = 'BAREED_LEGACY_SETUP_61'
    digests = @{
      'windows-x64' = 'ce5a0f7a79ac03d7837e72a344b191ec4539700283c9ba9ed18dafbb5c7be314'
      'macos-arm64' = '5a2e3073cd2d0411e5e5aeb15c6fe7e26742bafdb18d2b2592ad31826afa8189'
      'linux-x64'   = 'e506149b804aabad334900dbcbab756794ed49649ab645a9612f9d7abcccbc25'
    }
  }
  '0.6.64' = @{
    var = 'BAREED_LEGACY_SETUP_64'
    digests = @{
      'windows-x64' = '5dffb1271b916692c3835f63795c71496370bbeee6dcf9695e2b96325a0fa728'
      'macos-arm64' = 'c8fa6833347204063acca15469af1d9e0b0f4b947c6ca05c9d85fd501c4c85b1'
      'linux-x64'   = '1da8d1292bba2e54d83f39f42bed36175a97a15aac27fc4c2dc6a122328f7d04'
    }
  }
  '0.6.65' = @{
    var = 'BAREED_LEGACY_SETUP_65'
    digests = @{
      'windows-x64' = '012c53ada0bc80ea3a6339b8ed73e5f495f14220fbdbdb5d612e8b38432348ac'
      'macos-arm64' = '03c9e159e1a0b3c92a59c43c00d21bf9a2965b918f66d1cd6e214a789dd8cb02'
      'linux-x64'   = '3eae728846e117de54a9b187a01b9545b098676d71047cf072c937717131f509'
    }
  }
}
$suffix = if ($IsWindows) { '.exe' } else { '' }
# Side by side; the checks below catch a download that failed.
$releases.Keys | ForEach-Object -ThrottleLimit 4 -Parallel {
  gh release download "v$_" --repo Hamza-Labs-Core/Bareed --pattern "BareedSetup-$_-$env:PLATFORM$using:suffix" --dir $env:RUNNER_TEMP --clobber
}
foreach ($version in $releases.Keys) {
  $entry = $releases[$version]
  $legacy = Join-Path $env:RUNNER_TEMP "BareedSetup-$version-$env:PLATFORM$suffix"
  $hash = $entry.digests[$env:PLATFORM]
  if (!$hash -or !(Test-Path $legacy) -or (Get-FileHash $legacy).Hash -ne $hash) {
    throw "Could not verify the released $version installer"
  }
  if (!$IsWindows) { chmod 700 $legacy }
  "$($entry.var)=$legacy" >> $env:GITHUB_ENV
}
