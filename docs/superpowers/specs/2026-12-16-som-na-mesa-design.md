# Som na Mesa: ouvir os outros computadores do grupo

## Intenção

Com a Mesa (o grupo de teclado e mouse) ligada, o dono quer ouvir o som dos outros computadores
no computador onde estão os fones. O caso que motivou: os fones ligados na Casa (Windows), o Mac
ao lado, e ouvir o Mac pelos fones da Casa. Hoje a Mesa só leva teclado, mouse e área de
transferência: o desenho original
([2026-12-15-teclado-mouse-compartilhado-design.md](2026-12-15-teclado-mouse-compartilhado-design.md))
deixava "imagem ou som dos outros computadores" de fora. Este documento tira o som dessa lista.

## O que a pessoa vê e faz

Na página Mesa, cada computador do grupo, este incluído, tem um "Ouvir aqui". No máximo um fica
marcado. Sem nenhum marcado, ninguém manda som (como hoje).

```
Mesa                                                        [Parar]
Ligada, com Mac e Notebook. …
[ canvas com as caixas ]

Casa (este computador)     (•) Ouvir aqui
Mac                        ( ) Ouvir aqui   [Tirar]
Notebook                   ( ) Ouvir aqui   [Tirar]   Não manda som: precisa do macOS 13
```

- Marcar um computador faz ele receber e tocar o som de todos os outros do grupo, misturados,
  enquanto o grupo estiver ligado. O som não depende de onde está o ponteiro.
- Clicar de novo no marcado desmarca (ninguém escuta).
- A escolha vale para o grupo inteiro: marcar em qualquer computador muda em todos, como mover
  uma caixa no arranjo. Ela é guardada com o arranjo e volta na próxima vez que o
  grupo começar.
- Cada computador continua tocando o próprio som nas próprias caixas: o rdesk não muda o volume
  nem deixa ninguém mudo.
- Um computador que não consegue mandar o som mostra o motivo ao lado do nome, no lugar onde a
  lista já mostra outras faltas (por exemplo "precisa do macOS 13", "sem servidor de som",
  "versão do rdesk antiga"). Ele continua no grupo, e pode ser o que escuta.
- O que escuta não manda o próprio som a ninguém.

## Objetivos

- Ouvir os outros computadores da Mesa num só, com o atraso das sessões normais do rdesk.
- Mandar o som a partir do Windows (já existe), do Mac (macOS 13+) e do Linux.
- Quando a conexão com um computador cai e volta, o som dele volta sozinho.

## Fora do escopo

- Deixar mudas as caixas de quem manda (o dono escolheu não mexer).
- Som que acompanha o ponteiro.
- Microfone, ou som do que escuta indo para os outros.
- Mandar som de um computador para mais de um ao mesmo tempo.
- Volume por computador na Mesa (o volume é o do sistema de quem escuta).

## O que seria um fracasso

- O som atrapalhar o teclado e o mouse: atraso no ponteiro, ou o grupo caindo por causa do som.
- Eco ou realimentação (o que escuta mandando de volta o que recebeu).
- Um computador com rdesk antigo derrubar o grupo por não entender a escolha de quem escuta.
- Pedir uma permissão nova no Mac.

## Restrições

- **Mac:** o rdesk roda a partir do macOS 11; o som do sistema só pode ser capturado a partir do
  macOS 13. Num Mac mais antigo, ele não manda som e diz por quê.
- **Linux:** o Ubuntu 22.04 e o Mint 21 usam o PulseAudio; o Ubuntu 24.04, o Debian 13 e o Mint
  22 usam o PipeWire, que atende a mesma interface do PulseAudio (pipewire-pulse). O host Linux
  só tem som com a feature `screen` (como tela, teclado e mouse).
- **Formato:** o mesmo das sessões: Opus, 48 kHz, estéreo, pacotes de 20 ms
  (`crates/host/src/audio.rs`).
- **Permissões, hoje:** uma sessão de grupo nunca ouve o computador. O host corta as
  permissões dela a `GROUP_PERMS` = teclado e mouse + área de transferência
  (`session.rs`, `GROUP_PERMS` e `run`), só serve o som (`StreamOpen::Audio`) a quem tem
  `Perm::Audio`, e só lista `Feature::Audio` junto com `Perm::Screen`, que o grupo não tem. Do
  lado do cliente, `conn::spawn` (`rdesk-core`) apaga `opts.audio` de toda sessão de grupo. Um
  host sem tela (`screenless`) tira `Perm::Audio` de todo mundo. Tudo isso muda (ver "Como
  fica").
- **Versões misturadas:** o host decodifica as mensagens do grupo (`ExtClient::Group(GroupMsg)`,
  `session.rs`), então mudar o formato de `GroupPlan` ou `GroupMsg` quebra um host antigo no
  meio do caminho. A escolha de quem escuta precisa chegar só a quem a entende.

## Caminhos considerados

1. **Ligar o som nas sessões que o grupo já tem (escolhido).** Cada computador do grupo já
   mantém uma sessão de teclado e mouse com cada um dos outros (`extend/driver.rs`,
   `dial_one`, com `input_only::connect_opts`). O que escuta liga o som nessas sessões
   (`ConnectOpts::audio` e `Cmd::Audio`, que o `rdesk-core` já sabe fazer e mantém entre
   reconexões, depois de deixar de apagá-los nas sessões de grupo). Cada um toca com um
   `audio::Player` próprio, e o sistema mistura. A queda e a volta já são tratadas pela sessão.
   Pede que o host passe a deixar uma sessão de grupo ouvir o computador (ver "Como fica").
2. **Uma conexão só de som com cada computador.** Dobra as conexões e repete a lógica de
   reconectar do grupo. Descartado.
3. **O som passando por um computador do meio.** Mais atraso e nada em troca. Descartado.

Para o Mac: **ScreenCaptureKit** (escolhido, pela `objc2-screen-capture-kit`), macOS 13+, que usa a permissão de Gravação de Tela
que o host já pede. A alternativa, os *process taps* do Core Audio (macOS 14.2+), pede uma
permissão nova e só valeria para deixar o Mac mudo, o que ficou fora.

Para o Linux: **a interface do PulseAudio** (escolhido), gravando o monitor da saída padrão
(`@DEFAULT_MONITOR@`), que funciona tanto no PulseAudio quanto no PipeWire. Capturar direto pelo
PipeWire (já uma dependência para a tela) não pegaria o som no Ubuntu 22.04 nem no Mint 21.

## Como fica (decidido)

**Captura no host** (`crates/host/src/audio.rs`): `supported()` e `start()` ganham o Mac e o
Linux ao lado do Windows, com a mesma saída (pacotes Opus num `mpsc::Receiver`).
- Mac: um `SCStream` só de som (`captures_audio`, 48 kHz, 2 canais,
  `excludes_current_process_audio`), com a crate `objc2-screen-capture-kit` (a mesma família
  `objc2` 0.6 que o `xcap` já traz; sem a ponte em Swift da `screencapturekit`, que pede um
  runtime Swift e o macOS 12.3). O framework é ligado como *weak* (`-weak_framework
  ScreenCaptureKit`), para o app continuar abrindo no macOS 11 e 12. `supported()` é falso
  abaixo do macOS 13.
- Linux (feature `screen`): a API simples do PulseAudio, carregada da `libpulse-simple.so.0`
  quando usada (`libloading`, sem ligar na compilação: o `.deb` não ganha dependência nova, e o
  `rdesk update` instala com `dpkg -i`), gravação de `@DEFAULT_MONITOR@` em f32 48 kHz estéreo.
  `supported()` é falso sem servidor de som alcançável ou sem a biblioteca.
- Windows: sem mudança.

**Sessões de grupo podem ouvir** (decisão do desenho, não pedida pelo dono):
- `GROUP_PERMS` ganha `Perm::Audio`, sempre cruzada com as permissões da conta e com o que
  este computador permite (a opção de som de "Este computador", `config.rs`). Uma conta ou um
  computador que não deixa ouvir continua sem som no grupo.
- Numa sessão de grupo, `Feature::Audio` é listada com `Perm::Audio` e `audio::supported()`,
  sem exigir `Perm::Screen` (que o grupo não tem). Nas sessões normais nada muda.
- `conn::spawn` deixa de apagar `opts.audio` nas sessões de grupo (continua sem vídeo).
- Enquanto uma sessão de grupo ouve, o status do host diz isso junto do grupo, por exemplo
  "Grupo de teclado e mouse: Casa (ouvindo o som)", e o registro de atividade anota quando o
  som começa e para, como já faz com outras coisas da sessão. Quem está no Mac sabe que o som
  dele vai para a Casa.

**Quem escuta, no grupo:** `listener: Option<HostId>` faz parte do arranjo (o que o
coordenador e o driver chamam de plano). O que escuta, ao ver que é ele, liga o som nas sessões
com os outros membros; os outros não fazem nada além de servir o som que o host já serve.
Trocar de quem escuta, ou desmarcar, é uma mensagem própria do grupo (não muda o plano). A
mensagem leva quando a escolha foi feita (`seq`, nanossegundos do relógio, como o id do plano):
cada computador só aceita uma escolha mais nova que a que conhece, e só repassa a escolha (ao
voltar a conexão de um membro) quando conhece alguma, para um membro que volta com um valor velho
não desfazer a escolha feita enquanto estava fora.

**Compatibilidade:** a escolha anda numa mensagem ou campo que só vai a quem anunciou entender
(subir `EXT_REV` e/ou uma `Feature` nova listada às sessões de grupo). Um membro com rdesk
antigo fica no grupo sem som nos dois sentidos: o host dele recusa o som a sessões de grupo,
então ele não manda, e não entende a escolha, então não escuta. Ele aparece na lista com
"versão do rdesk antiga". Se o marcado for o antigo, ninguém manda som.

**Uma janela de sessão normal tocando o mesmo computador:** se o que escuta também tem uma
janela de sessão aberta com o Mac, com som, o som do Mac toca duas vezes. A Mesa não tenta
evitar isso: a janela tem o próprio botão de som. (Decisão do desenho.)

**Guardado:** `Saved` (`extend.toml`) ganha `listener: Option<String>` (o host ID como em
`SavedPlace::host`), com `#[serde(default)]`.

**Página Mesa** (`extend_panel.rs`): uma linha também para este computador, o "Ouvir aqui" em
cada linha, e o motivo de não mandar som. Os textos em português e inglês, como o resto (`t!`).

**Bandeja:** sem mudança.

## Para o construtor decidir

- O formato exato da mensagem de quem escuta e o gate de versão (respeitando a compatibilidade
  acima).
- Como o que escuta sabe por que um membro não manda som (por exemplo, `Feature::Audio`
  ausente nas features da sessão, ou o `AudioHost::Error` que o host já manda) e como isso
  chega à página.
- Detalhes de buffer e conversão de formato do ScreenCaptureKit e do PulseAudio (o
  `Resampler` e o `to_stereo` de `audio.rs` já existem).
- Dependências de sistema do pacote Linux: nenhuma nova (a `libpulse-simple.so.0` é carregada
  quando usada; sem ela, o computador só não manda som).

## Como provar

- Testes do coordenador/driver: marcar, trocar e desmarcar quem escuta; só o que escuta liga o
  som; um membro antigo não recebe a escolha.
- Teste de integração com host de teste: uma sessão de grupo com som ligado recebe
  `AudioHost::Start` e pacotes quando o host tem uma fonte de som (`audio::set_source`); com a
  conta ou o computador sem permissão de som, não recebe; uma sessão de grupo continua sem
  vídeo.
- `Saved` lê um `extend.toml` sem `listener`.
- Galeria: a página Mesa com quem escuta marcado e com um motivo de não mandar som.
- À mão: Mac → Casa (o caso que motivou), Linux (22.04 com PulseAudio e 24.04 com PipeWire)
  → Casa, e Casa → Mac.
