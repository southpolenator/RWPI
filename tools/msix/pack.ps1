param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$ReleaseDir,
    [Parameter(Mandatory)][string]$OutputDir,
    [switch]$Store
)

$ErrorActionPreference = 'Stop'
$kits = Get-ItemPropertyValue 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' KitsRoot10
$makeAppx = Get-ChildItem "$kits\bin\10.*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
    Select-Object -First 1
if (-not $makeAppx) { throw 'Install the Windows SDK with MakeAppx.exe.' }

[xml]$manifest = Get-Content -LiteralPath "$PSScriptRoot\AppxManifest.xml" -Raw -Encoding UTF8
$manifest.Package.Identity.SetAttribute('Version', $Version)
$languages = Get-Content -LiteralPath "$PSScriptRoot\..\..\crates\rwpi-app\locales\languages.txt" -Encoding UTF8
foreach ($line in $languages) {
    $resource = $manifest.CreateElement('Resource', $manifest.DocumentElement.NamespaceURI)
    $resource.SetAttribute('Language', $line.Split(' ')[0])
    [void]$manifest.Package.Resources.AppendChild($resource)
}
$name = "RWPI_${Version}_x64"
$thumbprint = $null
if ($Store) {
    $config = Join-Path $PSScriptRoot 'msix-store.json'
    if (-not (Test-Path -LiteralPath $config -PathType Leaf)) {
        throw "Missing Store identity. Create $config as described in README.md."
    }
    try {
        $identity = Get-Content -LiteralPath $config -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
        throw "Cannot read Store identity from $config. Check the file and JSON syntax."
    }
    foreach ($field in 'Name', 'Publisher', 'PublisherDisplayName') {
        if ($identity.$field -isnot [string] -or [string]::IsNullOrWhiteSpace($identity.$field)) {
            throw "Missing or invalid $field in $config."
        }
    }
    $manifest.Package.Identity.Name = $identity.Name
    $manifest.Package.Identity.Publisher = $identity.Publisher
    $manifest.Package.Properties.PublisherDisplayName = $identity.PublisherDisplayName
    $name += '_store'
} else {
    $thumbprint = $env:RWPI_MSIX_CERT_SHA1
    if (-not $thumbprint) { $name += '_unsigned' }
}
if ($thumbprint) {
    if ($thumbprint -notmatch '^[0-9a-f]{40}$') { throw 'Invalid RWPI_MSIX_CERT_SHA1 thumbprint.' }
    $cert = Get-Item -LiteralPath "Cert:\CurrentUser\My\$thumbprint"
    if (-not $cert.HasPrivateKey) { throw 'Signing requires a certificate with a private key.' }
    $manifest.Package.Identity.Publisher = $cert.Subject
}

# Stage only the package payload. Never publish a partially packed or failed signature.
$output = New-Item -ItemType Directory -Path $OutputDir -Force
$temp = New-Item -ItemType Directory -Path (Join-Path $output.FullName ([guid]::NewGuid()))
try {
    $stage = Join-Path $temp.FullName 'package'
    $assets = New-Item -ItemType Directory -Path "$stage\Assets" -Force
    & "$PSScriptRoot\..\..\crates\rwpi-app\resources\make-icon.ps1" -MsixAssets $assets.FullName
    Copy-Item -LiteralPath "$ReleaseDir\rwpi.exe", "$ReleaseDir\rwpi-service.exe" -Destination $stage
    Copy-Item -LiteralPath "$PSScriptRoot\..\..\LICENSE" -Destination $stage
    $manifest.Save("$stage\AppxManifest.xml")

    $package = Join-Path $temp.FullName "$name.msix"
    & $makeAppx.FullName pack /d $stage /p $package /h SHA256
    if ($LASTEXITCODE) { throw "MakeAppx failed with exit code $LASTEXITCODE" }
    if ($thumbprint) {
        $signTool = Join-Path $makeAppx.DirectoryName 'signtool.exe'
        & $signTool sign /fd SHA256 /sha1 $thumbprint $package
        if ($LASTEXITCODE) { throw "SignTool failed with exit code $LASTEXITCODE" }
    }
    $destination = Join-Path $output.FullName "$name.msix"
    Move-Item -LiteralPath $package -Destination $destination -Force
    Write-Host "Created $destination"
} finally {
    if ($temp.Parent.FullName -eq $output.FullName) {
        Remove-Item -LiteralPath $temp.FullName -Recurse -Force
    }
}
