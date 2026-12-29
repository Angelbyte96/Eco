# Gives the runner a microphone that hears what the computer plays: VB-CABLE, a
# virtual audio cable. Whatever plays on "CABLE Input" is recorded from "CABLE Output".
$ErrorActionPreference = 'Stop'
$dir = "$env:RUNNER_TEMP\vbcable"
curl.exe -fsSL --retry 3 -o "$dir.zip" https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip
if ($LASTEXITCODE) { throw 'VB-CABLE download failed' }
if ((Get-FileHash "$dir.zip").Hash -ne 'bc44e8974191a5a2427d6c979e2dab08dbb09925f3f435dfa2f0ba3e45b6eb90') { throw 'VB-CABLE has another hash' }
Expand-Archive "$dir.zip" $dir
# Trust the publisher of the driver first, or Windows asks in a dialog nobody answers.
$store = [Security.Cryptography.X509Certificates.X509Store]::new('TrustedPublisher', 'LocalMachine')
$store.Open('ReadWrite')
Get-ChildItem $dir -Include *.cat, *.sys, *.exe -Recurse | ForEach-Object { (Get-AuthenticodeSignature $_).SignerCertificate } |
  Where-Object { $_ } | Sort-Object Thumbprint -Unique | ForEach-Object { "trusting $($_.Subject)"; $store.Add($_) }
$store.Close()
$setup = Start-Process "$dir\VBCABLE_Setup_x64.exe" -ArgumentList '-i', '-h' -WorkingDirectory $dir -PassThru
if (!$setup.WaitForExit(120000)) { $setup.Kill(); throw 'the VB-CABLE setup did not end' }
foreach ($s in 'AudioEndpointBuilder', 'Audiosrv') { Set-Service $s -StartupType Automatic; Start-Service $s }
# Windows denies the microphone to programs until someone allows it.
$consent = 'SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone'
foreach ($k in "HKLM:\$consent", "HKCU:\$consent", "HKCU:\$consent\NonPackaged") {
  New-Item -Force $k | Out-Null; Set-ItemProperty $k Value Allow
}
Start-Sleep 5
Get-PnpDevice -Class AudioEndpoint, MEDIA -ErrorAction Ignore | Format-Table Status, Class, FriendlyName
if (!(Get-PnpDevice -Class AudioEndpoint -Status OK -ErrorAction Ignore | Where-Object FriendlyName -like '*CABLE Output*')) { throw 'no virtual microphone' }
