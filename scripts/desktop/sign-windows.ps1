# Windows bundler signing hook with Azure Trusted Signing and legacy PFX support.
#
# Legacy PFX inputs (inject via CI secrets, never commit):
#   WINDOWS_CERT_PFX_BASE64   base64 of the .pfx (OV/EV) signing certificate
#   WINDOWS_CERT_PASSWORD     password for the .pfx
#
# Usage: pwsh scripts/desktop/sign-windows.ps1 -Artifact path\to\DuDuClaw_x64.msi
param(
    [Parameter(Mandatory = $true)][string]$Artifact
)
$ErrorActionPreference = "Stop"

$file = (Get-Item -LiteralPath $Artifact).FullName
if ($env:WINDOWS_SIGN_METHOD -eq 'azure') {
    Import-Module -Name TrustedSigning -RequiredVersion 0.5.8
    Invoke-TrustedSigning -Endpoint $env:AZURE_TS_ENDPOINT `
        -CodeSigningAccountName $env:AZURE_TS_ACCOUNT `
        -CertificateProfileName $env:AZURE_TS_PROFILE `
        -Files $file -FileDigest SHA256 `
        -TimestampRfc3161 http://timestamp.acs.microsoft.com -TimestampDigest SHA256
}
else {
    if (-not $env:WINDOWS_CERT_PFX_BASE64) { throw "WINDOWS_CERT_PFX_BASE64 is required" }
    if (-not $env:WINDOWS_CERT_PASSWORD) { throw "WINDOWS_CERT_PASSWORD is required" }

    $signtool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source
    if (-not $signtool) {
        $sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin'
        $signtool = Get-ChildItem -LiteralPath $sdk -Directory |
            Where-Object { $_.Name -match '^\d+(\.\d+){3}$' } |
            Sort-Object -Property { [version]$_.Name } -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64/signtool.exe' } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
            Select-Object -First 1
    }
    if (-not $signtool) { throw "Cannot locate signtool.exe" }

    $pfx = Join-Path $env:RUNNER_TEMP ("duduclaw-{0}.pfx" -f [Guid]::NewGuid())
    try {
        [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERT_PFX_BASE64))
        & $signtool sign /f $pfx /p $env:WINDOWS_CERT_PASSWORD /fd SHA256 `
            /tr http://timestamp.digicert.com /td SHA256 $file
        if ($LASTEXITCODE -ne 0) { throw "SignTool failed with exit code $LASTEXITCODE" }
    }
    finally {
        Remove-Item -LiteralPath $pfx -Force -ErrorAction SilentlyContinue
    }
}

$signature = Get-AuthenticodeSignature -LiteralPath $file
if ($signature.Status -ne 'Valid' -or -not $signature.TimeStamperCertificate) {
    throw "Authenticode validation failed for $file"
}
