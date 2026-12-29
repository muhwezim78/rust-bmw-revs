# Listens for "Hey BMW" with the speech recogniser built into Windows, which costs almost no CPU.
# With -Phrases it also knows a fixed list of commands, for use before Whisper has downloaded.
# Prints one line per result: kind <TAB> confidence <TAB> milliseconds of audio <TAB> text
param([string]$Phrases = "", [int]$Parent = 0)
$ErrorActionPreference = 'Stop'
try {
    Add-Type -AssemblyName System.Speech
    $culture = New-Object System.Globalization.CultureInfo('en-US')
    $rec = New-Object System.Speech.Recognition.SpeechRecognitionEngine($culture)
    $rec.SetInputToDefaultAudioDevice()
} catch {
    [Console]::Out.WriteLine("ERROR`t0`t0`t$($_.Exception.Message)")
    [Console]::Out.Flush()
    exit 1
}
$wakeWords = @('hey b m w', 'hey bmw', 'hi b m w', 'okay b m w', 'hey beemer')

function New-Grammar([string]$name, [scriptblock]$build) {
    $gb = New-Object System.Speech.Recognition.GrammarBuilder
    $gb.Culture = $culture
    & $build $gb
    $g = New-Object System.Speech.Recognition.Grammar($gb)
    $g.Name = $name
    $rec.LoadGrammar($g)
}
# Just the wake words, and the wake words with anything after them ("hey BMW, sport mode").
New-Grammar 'WAKE' { param($gb) $gb.Append((New-Object System.Speech.Recognition.Choices(,[string[]]$wakeWords))) }
New-Grammar 'WAKE+' { param($gb) $gb.Append((New-Object System.Speech.Recognition.Choices(,[string[]]$wakeWords))); $gb.AppendWildcard() }
if ($Phrases -and (Test-Path $Phrases)) {
    $list = [string[]](Get-Content -LiteralPath $Phrases | Where-Object { $_.Trim() })
    if ($list.Count -gt 0) {
        # Commands, with or without the wake words in front.
        New-Grammar 'CMD' {
            param($gb)
            $gb.Append((New-Object System.Speech.Recognition.GrammarBuilder((New-Object System.Speech.Recognition.Choices(,[string[]]$wakeWords)))), 0, 1)
            $gb.Append((New-Object System.Speech.Recognition.Choices(,$list)))
        }
    }
}
$rec.InitialSilenceTimeout = [TimeSpan]::FromSeconds(20)
$rec.BabbleTimeout = [TimeSpan]::FromSeconds(8)
$rec.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(350)
$rec.EndSilenceTimeoutAmbiguous = [TimeSpan]::FromMilliseconds(500)
[Console]::Out.WriteLine("READY`t1`t0`t")
[Console]::Out.Flush()
while ($true) {
    if ($Parent -gt 0) {
        try { [void][System.Diagnostics.Process]::GetProcessById($Parent) } catch { exit 0 }
    }
    try { $r = $rec.Recognize([TimeSpan]::FromSeconds(10)) } catch { Start-Sleep -Milliseconds 500; continue }
    if ($null -eq $r) { continue }
    $ms = 0
    if ($r.Audio) { $ms = [int]$r.Audio.Duration.TotalMilliseconds }
    $conf = [math]::Round($r.Confidence, 2).ToString([System.Globalization.CultureInfo]::InvariantCulture)
    [Console]::Out.WriteLine("$($r.Grammar.Name)`t$conf`t$ms`t$($r.Text)")
    [Console]::Out.Flush()
}
