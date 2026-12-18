<#
.SYNOPSIS
    Instala o rdesk-host num Windows 7 SP1 (64 ou 32 bits) e o cadastra no servidor com uma
    chave de cadastro.

.DESCRIPTION
    1. Instala a raiz da Let's Encrypt (ISRG Root X1) no Windows, se faltar: um Windows 7 sem
       atualizações não a tem, e sem ela o download pelo HTTPS falha.
    2. Baixa o rdesk-host para Windows 7 (64 ou 32 bits, conforme este Windows) do servidor.
       Se houver um rdesk-host*.exe na pasta deste script (ou com -Exe), usa esse arquivo.
    3. Instala o serviço e cadastra o computador com a chave (ele entra na hora, sem aprovação).
    4. Põe a pasta do programa no PATH, para o comando "rdesk" funcionar em janelas novas.
    5. Com -Port, grava a porta UDP no host.toml e reinicia o serviço.
    6. Espera o host confirmar que entrou no servidor.

    Funciona no PowerShell 2.0 que vem no Windows 7. Rode como administrador:

        powershell -ExecutionPolicy Bypass -File .\install-host-win7.ps1 -Server rdesk.exemplo.com -Key rdk_...

    Rodar de novo é seguro: ele atualiza o programa e mantém o cadastro.

.PARAMETER Server
    O servidor rdesk, por exemplo rdesk.exemplo.com.

.PARAMETER Key
    A chave de cadastro (rdk_...), criada no app em Computadores > Adicionar.

.PARAMETER Name
    O nome do computador no servidor (padrão: o nome do Windows).

.PARAMETER Port
    A porta UDP para conexões diretas (padrão: a do host, 7420).

.PARAMETER Exe
    Um rdesk-host já baixado, em vez de baixar do servidor.
#>
param(
    [Parameter(Mandatory = $true)][string]$Server,
    [Parameter(Mandatory = $true)][string]$Key,
    [string]$Name = $env:COMPUTERNAME,
    [int]$Port = 0,
    [string]$Exe = ""
)

$ErrorActionPreference = "Stop"

function Write-Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }
function Stop-WithError($text) { Write-Host "ERRO: $text" -ForegroundColor Red; exit 1 }

# --- Administrador --------------------------------------------------------------------------
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Stop-WithError "abra o PowerShell como administrador (botão direito > Executar como administrador) e rode de novo."
}
if (-not $Key.StartsWith("rdk_")) {
    Stop-WithError "a chave de cadastro começa com rdk_ (crie em Computadores > Adicionar, no app)."
}

$hostName = ($Server -replace '^https?://', '').TrimEnd('/')
$base = "https://$hostName"
$is64 = ($env:PROCESSOR_ARCHITECTURE -eq "AMD64") -or ($env:PROCESSOR_ARCHITEW6432 -eq "AMD64")
$bits = if ($is64) { "64" } else { "32" }

# --- 1. Raiz da Let's Encrypt ---------------------------------------------------------------
# ISRG Root X1, de https://letsencrypt.org/certs/isrgrootx1.der
# SHA-256 96:BC:EC:06:26:49:76:F3:74:60:77:9A:CF:28:C5:A7:CF:E8:A3:C0:AA:E1:1A:8F:FC:EE:05:C0:BD:DF:08:C6
$isrgThumbprint = "CABD2A79A1076A31F21D253635CB039D4329A5E8"
$isrgRootX1 = @"
MIIFazCCA1OgAwIBAgIRAIIQz7DSQONZRGPgu2OCiwAwDQYJKoZIhvcNAQELBQAw
TzELMAkGA1UEBhMCVVMxKTAnBgNVBAoTIEludGVybmV0IFNlY3VyaXR5IFJlc2Vh
cmNoIEdyb3VwMRUwEwYDVQQDEwxJU1JHIFJvb3QgWDEwHhcNMTUwNjA0MTEwNDM4
WhcNMzUwNjA0MTEwNDM4WjBPMQswCQYDVQQGEwJVUzEpMCcGA1UEChMgSW50ZXJu
ZXQgU2VjdXJpdHkgUmVzZWFyY2ggR3JvdXAxFTATBgNVBAMTDElTUkcgUm9vdCBY
MTCCAiIwDQYJKoZIhvcNAQEBBQADggIPADCCAgoCggIBAK3oJHP0FDfzm54rVygc
h77ct984kIxuPOZXoHj3dcKi/vVqbvYATyjb3miGbESTtrFj/RQSa78f0uoxmyF+
0TM8ukj13Xnfs7j/EvEhmkvBioZxaUpmZmyPfjxwv60pIgbz5MDmgK7iS4+3mX6U
A5/TR5d8mUgjU+g4rk8Kb4Mu0UlXjIB0ttov0DiNewNwIRt18jA8+o+u3dpjq+sW
T8KOEUt+zwvo/7V3LvSye0rgTBIlDHCNAymg4VMk7BPZ7hm/ELNKjD+Jo2FR3qyH
B5T0Y3HsLuJvW5iB4YlcNHlsdu87kGJ55tukmi8mxdAQ4Q7e2RCOFvu396j3x+UC
B5iPNgiV5+I3lg02dZ77DnKxHZu8A/lJBdiB3QW0KtZB6awBdpUKD9jf1b0SHzUv
KBds0pjBqAlkd25HN7rOrFleaJ1/ctaJxQZBKT5ZPt0m9STJEadao0xAH0ahmbWn
OlFuhjuefXKnEgV4We0+UXgVCwOPjdAvBbI+e0ocS3MFEvzG6uBQE3xDk3SzynTn
jh8BCNAw1FtxNrQHusEwMFxIt4I7mKZ9YIqioymCzLq9gwQbooMDQaHWBfEbwrbw
qHyGO0aoSCqI3Haadr8faqU9GY/rOPNk3sgrDQoo//fb4hVC1CLQJ13hef4Y53CI
rU7m2Ys6xt0nUW7/vGT1M0NPAgMBAAGjQjBAMA4GA1UdDwEB/wQEAwIBBjAPBgNV
HRMBAf8EBTADAQH/MB0GA1UdDgQWBBR5tFnme7bl5AFzgAiIyBpY9umbbjANBgkq
hkiG9w0BAQsFAAOCAgEAVR9YqbyyqFDQDLHYGmkgJykIrGF1XIpu+ILlaS/V9lZL
ubhzEFnTIZd+50xx+7LSYK05qAvqFyFWhfFQDlnrzuBZ6brJFe+GnY+EgPbk6ZGQ
3BebYhtF8GaV0nxvwuo77x/Py9auJ/GpsMiu/X1+mvoiBOv/2X/qkSsisRcOj/KK
NFtY2PwByVS5uCbMiogziUwthDyC3+6WVwW6LLv3xLfHTjuCvjHIInNzktHCgKQ5
ORAzI4JMPJ+GslWYHb4phowim57iaztXOoJwTdwJx4nLCgdNbOhdjsnvzqvHu7Ur
TkXWStAmzOVyyghqpZXjFaH3pO3JLF+l+/+sKAIuvtd7u+Nxe5AW0wdeRlN8NwdC
jNPElpzVmbUq4JUagEiuTDkHzsxHpFKVK7q4+63SM1N95R1NbdWhscdCb+ZAJzVc
oyi3B43njTOQ5yOf+1CceWxG1bQVs5ZufpsMljq4Ui0/1lvh+wjChP4kqKOJ2qxq
4RgqsahDYVvTH9w7jXbyLeiNdd8XM2w9U/t7y0Ff/9yi0GE44Za4rF2LN9d11TPA
mRGunUHBcnWEvgJBQl9nJEiU0Zsnvgc/ubhPgXRR4Xq37Z0j4r7g1SgEEzwxA57d
emyPxgcYxn/eR44/KJ4EBs+lVDR3veyJm+kXQ99b21/+jh5Xos1AnX5iItreGCc=
"@

Write-Step "Raiz da Let's Encrypt (ISRG Root X1)"
$store = New-Object Security.Cryptography.X509Certificates.X509Store("Root", "LocalMachine")
$store.Open("ReadWrite")
try {
    $have = $store.Certificates | Where-Object { $_.Thumbprint -eq $isrgThumbprint }
    if ($have) {
        Write-Host "    já instalada"
    } else {
        $cert = New-Object Security.Cryptography.X509Certificates.X509Certificate2(, [Convert]::FromBase64String(($isrgRootX1 -replace '\s', '')))
        if ($cert.Thumbprint -ne $isrgThumbprint) { Stop-WithError "o certificado embutido não confere (impressão digital $($cert.Thumbprint))." }
        $store.Add($cert)
        Write-Host "    instalada"
    }
} finally {
    $store.Close()
}

# --- 2. O programa --------------------------------------------------------------------------
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not $Exe) {
    $local = Get-ChildItem -Path $scriptDir -Filter "rdesk-host*.exe" -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($local) { $Exe = $local.FullName }
}
if ($Exe) {
    Write-Step "Usando $Exe"
    if (-not (Test-Path $Exe)) { Stop-WithError "$Exe não existe." }
} else {
    $route = if ($is64) { "windows7-host" } else { "windows7-x86-host" }
    $url = "$base/download/$route"
    $Exe = Join-Path $env:TEMP "rdesk-host@$hostName.exe"
    Write-Step "Baixando o rdesk-host para Windows 7 de $bits bits ($url)"
    # TLS 1.2: o servidor não aceita versões mais antigas. No PowerShell 2.0, só funciona com
    # o .NET atualizado (ou o WMF 5.1 instalado).
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]3072
    } catch {
        Write-Warning "este PowerShell não liga o TLS 1.2; o download pode falhar (instale o WMF 5.1, ou veja abaixo)."
    }
    try {
        (New-Object Net.WebClient).DownloadFile($url, $Exe)
    } catch {
        $e = $_.Exception
        while ($e.InnerException) { $e = $e.InnerException }
        Stop-WithError ("não foi possível baixar: $($e.Message)`n" +
            "       Baixe o arquivo em outro computador ($url), copie para a pasta deste script e rode de novo.")
    }
}
$bytes = [IO.File]::ReadAllBytes($Exe)
if ($bytes.Length -lt 1000000 -or $bytes[0] -ne 0x4D -or $bytes[1] -ne 0x5A) {
    Stop-WithError "$Exe não é um programa do Windows (o servidor respondeu outra coisa: confira o endereço e se ele está na versão 0.14.1 ou mais nova)."
}

# --- 3. Instalar e cadastrar ----------------------------------------------------------------
$logPath = Join-Path $env:ProgramData "rdesk\logs\host.log"
$logStart = 0
if (Test-Path $logPath) { $logStart = (Get-Item $logPath).Length }

Write-Step "Instalando o serviço e cadastrando '$Name' em $hostName"
& $Exe install --server $base --key $Key --name $Name
if ($LASTEXITCODE -ne 0) { Stop-WithError "a instalação falhou (código $LASTEXITCODE)." }

$service = Get-WmiObject Win32_Service -Filter "Name='rdesk'"
if (-not $service) { Stop-WithError "o serviço rdesk não apareceu depois da instalação." }
$programExe = if ($service.PathName -match '^"([^"]+)"') { $Matches[1] } else { ($service.PathName -split ' ')[0] }
$programDir = Split-Path -Parent $programExe

# --- 4. PATH --------------------------------------------------------------------------------
Write-Step "Comando 'rdesk' no PATH ($programDir)"
$machinePath = [Environment]::GetEnvironmentVariable("Path", "Machine")
$parts = $machinePath -split ';' | Where-Object { $_ -ne "" }
if ($parts | Where-Object { $_.TrimEnd('\') -ieq $programDir.TrimEnd('\') }) {
    Write-Host "    já estava"
} else {
    [Environment]::SetEnvironmentVariable("Path", ($machinePath.TrimEnd(';') + ";" + $programDir), "Machine")
    Write-Host "    adicionado (vale nas janelas abertas daqui em diante)"
}
if (-not (($env:Path -split ';') -contains $programDir)) { $env:Path = $env:Path.TrimEnd(';') + ";" + $programDir }

# --- 5. Porta UDP ---------------------------------------------------------------------------
if ($Port -gt 0) {
    Write-Step "Porta UDP $Port"
    $toml = Join-Path $env:ProgramData "rdesk\host.toml"
    $lines = @()
    if (Test-Path $toml) { $lines = @([IO.File]::ReadAllLines($toml)) }
    # A porta fica no começo do arquivo, antes de qualquer [seção].
    $section = $lines.Count
    for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match '^\s*\[') { $section = $i; break } }
    $done = $false
    for ($i = 0; $i -lt $section; $i++) {
        if ($lines[$i] -match '^\s*port\s*=') { $lines[$i] = "port = $Port"; $done = $true }
    }
    if (-not $done) { $lines = @("port = $Port") + $lines }
    [IO.File]::WriteAllText($toml, (($lines -join "`r`n") + "`r`n"), (New-Object Text.UTF8Encoding($false)))
    Restart-Service rdesk
    Write-Host "    gravada em $toml; serviço reiniciado"
}

# --- 6. Entrou no servidor? -----------------------------------------------------------------
Write-Step "Esperando o host entrar em $hostName"
# O que o host escreveu no log desde a instalação (o serviço o mantém aberto para escrita).
function Read-NewLog {
    $fs = New-Object IO.FileStream($logPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
    try {
        if ($fs.Length -ge $logStart) { [void]$fs.Seek($logStart, [IO.SeekOrigin]::Begin) }
        (New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)).ReadToEnd()
    } finally {
        $fs.Close()
    }
}
$result = $null
for ($t = 0; $t -lt 90 -and -not $result; $t += 3) {
    Start-Sleep -Seconds 3
    if (-not (Test-Path $logPath)) { continue }
    $new = Read-NewLog
    if ($new -match '(Added to|Adicionado a) [^\r\n]+') { $result = "ok"; Write-Host "    $($Matches[0])" -ForegroundColor Green }
    elseif ($new -match '(Cannot join|Não foi possível entrar em) [^\r\n]+') { $result = "erro"; $why = $Matches[0] }
}
if ($result -ne "ok") {
    if ($result -eq "erro") {
        Write-Host "    $why" -ForegroundColor Red
        if ($why -match 'UnknownIssuer') { Write-Host "    O host é anterior à 0.14.1: baixe a versão nova e rode de novo." -ForegroundColor Yellow }
    } else {
        Write-Host "    Sem confirmação em 90 s. Se ele já estava cadastrado, isso é normal." -ForegroundColor Yellow
    }
    Write-Host "    Últimas linhas de ${logPath}:"
    if (Test-Path $logPath) { (Read-NewLog) -split "`r?`n" | Select-Object -Last 15 | ForEach-Object { Write-Host "      $_" } }
}

Write-Host ""
Write-Host "Pronto. Serviço: $((Get-Service rdesk).Status). Programa: $programExe" -ForegroundColor Green
Write-Host "Abra um PowerShell novo para usar o comando 'rdesk'."
if ($result -eq "erro") { exit 1 }
