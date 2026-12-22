# Run from the repository root, on the same Windows x64 toolchain as cargo msix.
$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Cannot read workspace version.' }
$version = ($metadata.packages | Where-Object name -eq 'rwpi-app').version
if ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { throw 'Expected a numeric release version.' }
if ($env:GITHUB_REF_TYPE -eq 'tag' -and $env:GITHUB_REF_NAME -cnotin @($version, "v$version")) {
    throw "Release tag must match workspace version $version or v$version."
}
if ($env:RWPI_MSIX_CERT_SHA1) { throw 'This workflow expects an unsigned, non-Store build.' }

cargo msix
if ($LASTEXITCODE) { throw 'MSIX build failed.' }

$bin = Join-Path $metadata.target_directory 'x86_64-pc-windows-msvc\release'
$installer = Join-Path $metadata.target_directory "msix\RWPI_$version.0_x64_unsigned.msix"
$executables = Get-Item -LiteralPath "$bin\rwpi.exe", "$bin\rwpi-service.exe"
foreach ($exe in $executables) {
    if ($exe.VersionInfo.ProductVersion -ne $version -or $exe.VersionInfo.FileVersion -ne $version) {
        throw "Unexpected version on $($exe.Name)."
    }
}

$out = New-Item -ItemType Directory -Path 'target\ci' -Force
$zip = Join-Path $out.FullName "RWPI-$version-x64.zip"
Compress-Archive -LiteralPath ($executables.FullName + @('LICENSE', 'tools\ci\README.txt')) -DestinationPath $zip -Force
$msix = Copy-Item -LiteralPath $installer -Destination $out.FullName -Force -PassThru
$checksums = foreach ($file in Get-Item -LiteralPath $zip, $msix.FullName) {
    $hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $($file.Name)"
}
Set-Content -LiteralPath (Join-Path $out.FullName 'SHA256SUMS.txt') -Value $checksums -Encoding ascii
if ($env:GITHUB_OUTPUT) {
    Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value "version=$version" -Encoding utf8
}
