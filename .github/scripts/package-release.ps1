function New-GameFocusPackage {
    param([Parameter(Mandatory)][string] $ver)
    $ErrorActionPreference = 'Stop'
    New-Item -ItemType Directory -Force -Path dist, stage | Out-Null
    Copy-Item target/release/GameFocus.exe, target/release/WebView2Loader.dll, README.md, CHANGELOG.md stage/
    Compress-Archive -Path stage/* -DestinationPath dist/GameFocus-windows-x64.zip -Force

    function Find-Iscc {
      $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
      if ($cmd) { return $cmd.Source }
      foreach ($candidate in @(
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
      )) {
        if ($candidate -and (Test-Path $candidate)) { return $candidate }
      }
      return $null
    }

    $distDir = (Resolve-Path "dist").Path
    $iscc = Find-Iscc
    $compiled = $false
    if ($iscc) {
      & $iscc "/Q" "/DMyAppVersion=$ver" "/O$distDir" "installer\GameFocus.iss"
      if ($LASTEXITCODE -eq 0) {
        $compiled = $true
      }
    }
    if (-not $compiled) {
      choco upgrade innosetup -y --no-progress
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
      $iscc = Find-Iscc
      if (-not $iscc) { throw "ISCC.exe not found after choco upgrade innosetup" }
      & $iscc "/Q" "/DMyAppVersion=$ver" "/O$distDir" "installer\GameFocus.iss"
      if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    $setupName = "GameFocus_Setup_$ver.exe"
    if (-not (Test-Path "dist/$setupName")) {
      throw "Installer was not generated: dist/$setupName"
    }
}

function Write-GameFocusChecksums {
    param([Parameter(Mandatory)][string] $ver)
    $ErrorActionPreference = 'Stop'
    $setupName = "GameFocus_Setup_$ver.exe"
    $sums = foreach ($f in @($setupName, "GameFocus-windows-x64.zip")) {
      $h = (Get-FileHash "dist/$f" -Algorithm SHA256).Hash
      "$h  $f"
    }
    $sums | Set-Content -Path dist/SHA256SUMS.txt -Encoding ascii
}
