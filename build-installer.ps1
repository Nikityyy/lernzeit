# Builds the release files. Lernzeit.exe installs itself when it runs under the name
# Lernzeit-Setup-<version>.exe, so the setup is a renamed copy of the app.
$ErrorActionPreference = 'Stop'
Push-Location $PSScriptRoot
try {
    $manifest = Get-Content Cargo.toml -Raw
    $version = [regex]::Match($manifest, '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"').Groups[1].Value
    if (-not $version) { throw 'Could not read the version from Cargo.toml.' }
    # Cargo reports progress on stderr, which Windows PowerShell would treat as an error.
    cmd /c "cargo build --release --locked 2>&1"
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
    $dir = Join-Path $PSScriptRoot 'target\installer'
    New-Item -ItemType Directory -Force $dir | Out-Null
    # The setup for new installs, and the plain exe installed copies download to update.
    $setup = Join-Path $dir "Lernzeit-Setup-$version.exe"
    $exe = Join-Path $dir 'Lernzeit.exe'
    foreach ($file in $setup, $exe) {
        Copy-Item -LiteralPath 'target\release\lernzeit.exe' -Destination $file -Force
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $([IO.Path]::GetFileName($file))" | Set-Content -Encoding ascii "$file.sha256"
    }
    Write-Output $setup, $exe
} finally {
    Pop-Location
}
