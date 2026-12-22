# Run from the repository root, on the same Windows x64 toolchain as cargo msix.
param([switch]$CheckVersion)

$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Cannot read workspace version.' }
$base = ($metadata.packages | Where-Object name -eq 'rwpi-app').version
if ($base -notmatch '^[1-9][0-9]*\.[0-9]+\.[0-9]+$' -or
    ($base.Split('.') | Where-Object { [long]$_ -gt 65535 })) {
    throw "Expected a numeric Windows release version with fields up to 65535, got '$base'."
}
if ($env:GITHUB_REF_TYPE -eq 'tag' -and $env:GITHUB_REF_NAME -cnotin @($base, "v$base")) {
    throw "Release tag '$env:GITHUB_REF_NAME' must match workspace version $base or v$base."
}
$revision = $env:RWPI_BUILD_NUMBER
if ($null -eq $revision) {
    $revision = '0'
} elseif ($revision -notmatch '^[1-9][0-9]{0,4}$' -or [int]$revision -gt 65535) {
    throw "RWPI_BUILD_NUMBER must be between 1 and 65535, got '$revision'."
}
$packageVersion = "$base.$revision"
$version = if ($revision -eq '0') { $base } else { $packageVersion }
Write-Host "Workspace $base, Windows package $packageVersion"
if ($CheckVersion) { return }
if ($env:RWPI_MSIX_CERT_SHA1) { throw 'This workflow expects an unsigned, non-Store build.' }

cargo msix
if ($LASTEXITCODE) { throw 'MSIX build failed.' }

$bin = Join-Path $metadata.target_directory 'x86_64-pc-windows-msvc\release'
$installer = Join-Path $metadata.target_directory "msix\RWPI_${packageVersion}_x64_unsigned.msix"
$executables = Get-Item -LiteralPath "$bin\rwpi.exe", "$bin\rwpi-service.exe"
foreach ($exe in $executables) {
    $info = $exe.VersionInfo
    if ($info.ProductVersion -ne $version -or $info.FileVersion -ne $version -or
        $info.FileVersionRaw -ne [version]$packageVersion -or $info.ProductVersionRaw -ne [version]$packageVersion) {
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
# Keep carriage returns out of the filenames read by sha256sum on Linux.
Set-Content -LiteralPath (Join-Path $out.FullName 'SHA256SUMS.txt') -Encoding ascii -NoNewline -Value (
    ($checksums -join "`n") + "`n"
)
if ($env:GITHUB_OUTPUT) {
    Add-Content -LiteralPath $env:GITHUB_OUTPUT -Value "version=$version" -Encoding utf8
}
