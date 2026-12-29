# Speaks each line read from stdin with a built-in Windows voice (British and female if there is one),
# for use until the Piper voice has downloaded. Prints DONE after each line.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$s.SetOutputToDefaultAudioDevice()
$voices = $s.GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object { $_.VoiceInfo }
$pick = $voices | Where-Object { $_.Culture.Name -eq 'en-GB' -and $_.Gender -eq 'Female' } | Select-Object -First 1
if (-not $pick) { $pick = $voices | Where-Object { $_.Culture.Name -like 'en-*' -and $_.Gender -eq 'Female' } | Select-Object -First 1 }
if ($pick) { $s.SelectVoice($pick.Name) }
$s.Rate = 1
[Console]::Out.WriteLine("READY")
[Console]::Out.Flush()
while ($null -ne ($line = [Console]::In.ReadLine())) {
    if ($line.Trim()) { try { $s.Speak($line) } catch {} }
    [Console]::Out.WriteLine("DONE")
    [Console]::Out.Flush()
}
