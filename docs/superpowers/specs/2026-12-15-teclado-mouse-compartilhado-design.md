# Teclado e mouse compartilhados entre computadores (desenho)

Data: 2026-12-15. Fase 1 de "integrar várias máquinas" (as próximas, fora deste documento:
arrastar arquivos pela borda, mandar janelas).

## Intenção

O dono tem 2 ou 3 computadores na mesma mesa (um Mac, um Windows, às vezes 2–3 Linux) e
hoje troca o teclado e o mouse de um para outro. Ele quer usar o teclado e o mouse de
qualquer um deles em todos, passando o cursor pela borda da tela, como o Universal Control
do Mac: sem janela no meio, sem atalho para atravessar, e voltando para o app em que estava.

Casos de uso, nas palavras dele:

1. Do Mac, controlar 1 Windows e 2–3 Linux (os Linux são raros, mas acontecem).
2. Do Windows, controlar o Mac.
3. Do Linux, controlar o Windows.

Não fica ligado sempre: **ele decide quando ligar**. Uma vez ligado, o controle é
**compartilhado**: o computador cujo teclado ou mouse ele tocar é quem manda.

**Pré-requisito, feito antes e separado:** a regra de uma sessão por computador muda para
"a sessão mais nova assume, e a mais antiga recebe o aviso de quem assumiu" (veja
[Sessões ao mesmo tempo](#sessões-ao-mesmo-tempo)).

## Objetivos

- Ligar o recurso a partir do computador em que se está, escolhendo e arranjando os
  computadores do grupo; os outros entram no grupo sozinhos.
- O cursor atravessa as bordas entre os computadores conforme o arranjo; o teclado vai
  junto, inclusive o que o sistema guarda para si (Cmd+Tab, tecla Windows, Alt+Tab).
- Quem manda é quem foi tocado por último; qualquer computador do grupo que possa mandar
  manda.
- O foco não muda no computador de onde o cursor sai: ao voltar, ele está no mesmo app.
- A área de transferência continua sincronizada (já existe nas sessões de teclado e mouse).
- Saída garantida: Ctrl+Alt+Esc (Ctrl+Option+Esc no Mac) e volta automática quando a
  conexão cai.

## Não objetivos (desta fase)

- Arrastar arquivos pela borda; mandar ou transmitir janelas.
- Imagem ou som dos outros computadores (o grupo é só teclado e mouse).
- Ficar ligado sozinho ao iniciar o app ou ao ver os computadores juntos.
- Linux em Wayland *mandando* quando o portal de captura não existe (Ubuntu 22.04/GNOME 42):
  ele entra só para receber.

## Anti-objetivos (falharia mesmo funcionando)

- Roubar o foco a cada travessia (o caminho "janela invisível que prende o cursor" foi
  descartado por isso).
- Deixar o teclado ou o mouse físico de algum computador sem resposta: a entrada local de
  cada computador nunca é bloqueada pelo grupo, e nenhuma tecla ou botão fica preso do
  outro lado depois de uma travessia, de uma queda ou de Parar.
- Dar a um computador mais poder do que a conta dele tem: entrar no grupo não concede
  acesso; cada computador só manda nos outros com o acesso que a sua própria conta tem.
- Capturar entrada quando o recurso não está ligado.

## Como o dono usa

**Ligar.** Em *Computadores*, a ação **Estender teclado e mouse…** (nome provisório) abre
um painel com as telas deste computador no meio; os outros computadores (online, com acesso
de teclado e mouse) são arrastados para os lados, como em *Ajustes → Monitores* do Mac. Um
computador pode encostar em outro remoto, não só neste.

```
          ┌────────┐
          │ linux1 │
┌───────┐ ├────────┴──┐ ┌────────┐
│ Casa  │ │  Este Mac │ │ linux2 │
│ (Win) │ │           │ │        │
└───────┘ └───────────┘ └────────┘
            [ Começar ]
```

O arranjo é **um só para o grupo** (as telas estão na mesma mesa); fica salvo no computador
que liga e é enviado aos outros ao começar. Cada um deduz seus lados a partir dele.

**Começar.** Este computador avisa os outros pela conexão do rdesk; cada um liga a própria
captura e abre as conexões de teclado e mouse de que precisa. Os computadores formam um
**grupo**.

**Durante.**
- O cursor de quem manda sai pela borda e aparece no vizinho na mesma altura proporcional;
  o teclado vai junto. Na volta, reaparece onde saiu.
- Mexer no teclado ou mouse de outro computador do grupo faz dele quem manda.
- O teclado e o mouse físicos de cada computador continuam funcionando nele; dois mexendo no
  mesmo computador movem o mesmo cursor.
- Ctrl+Alt+Esc traz o controle para o computador cujo teclado está sendo usado.
- Se a conexão com um computador cai, o cursor volta na hora para o computador cujo teclado e
  mouse estão em uso, e aparece um aviso. Enquanto o grupo estiver ligado, o computador que
  caiu volta para o grupo sozinho quando a conexão voltar (aviso de que voltou). Se quem caiu
  foi o computador que ligou o grupo, o grupo continua: depois de começar, ele não tem papel
  especial.
- Uma borda que dá num computador que quem manda agora não alcança (por exemplo, cadastrado
  em outra conta) é parede para ele: o cursor não atravessa nem pula para o seguinte.

**Quem pode mandar.** O app do rdesk aberto no computador, com uma conta que tenha teclado e
mouse nos outros. Quem não pode (só o host, por exemplo um Linux só acessado; um Windows na
tela de login; um Wayland sem portal de captura) entra só para receber.

**Parar.** *Parar* na bandeja de qualquer um encerra o grupo inteiro. Fechar o app num
computador tira só ele do grupo.

**Nos outros computadores.** O aviso de sessão mostra que estão num grupo. Valem as
permissões existentes e o "perguntar a quem está no computador", quando ligado.

**Primeira vez no Mac.** O app explica e pede Acessibilidade e Monitoramento de Entrada.

## Sessões ao mesmo tempo

Hoje o host aceita uma sessão por vez (`crates/host/src/server.rs`, a vaga `current`): a mais
nova da mesma pessoa substitui a antiga (`close::REPLACED`), a de outra pessoa é recusada
(`close::BUSY`), e um agente de IA nunca tira uma pessoa (a pessoa assume no lugar dele).

Decidido pelo dono, nesta ordem:

1. **Antes do grupo, mudança separada:** a sessão mais nova assume, seja de quem for, e a
   antiga recebe o aviso de quem assumiu ("Fulano assumiu este computador"). Continua valendo
   que um agente de IA não tira uma pessoa. Tem desenho próprio, curto.
2. **No grupo:** as sessões do grupo (teclado e mouse, sem imagem) não ocupam a vaga da sessão
   normal. Convivem entre si (o Mac e o Windows ligados ao mesmo Linux) e com uma sessão normal
   aberta (por exemplo, você vendo a tela da Casa pelo notebook). Um computador onde um agente
   de IA está trabalhando fica fora do grupo, com aviso, para ninguém disputar o cursor; o
   mesmo vale se o agente entrar depois (o computador sai do grupo).
3. **Duas pessoas vendo a mesma tela ao mesmo tempo:** projeto futuro, fora daqui.

## Restrições por sistema

| Sistema | Mandar (capturar) | Receber (onde está o cursor) |
|---|---|---|
| Windows | Ganchos de baixo nível de teclado e mouse no app da sessão do usuário (o de teclado já existe no modo Só teclado e mouse) | Exato |
| macOS | `CGEventTap` (Acessibilidade + Monitoramento de Entrada); o *Secure Input* em campos de senha impede a captura | Exato |
| Linux X11 (Mint/Cinnamon) | XInput2 / grab do X | Exato |
| Linux Wayland, GNOME 46+ (Ubuntu 24.04, Debian 13) | Portal *InputCapture* + libei | Estimado (o compositor move o cursor; o host não sabe onde ele está) |
| Linux Wayland, GNOME 42 (Ubuntu 22.04) | Não (só recebe; ou a sessão "Ubuntu em Xorg") | Estimado |

As versões do GNOME e a disponibilidade do portal vêm de memória e devem ser conferidas
logo no começo.

## Abordagens consideradas

- **A. Captura global no app da bandeja (escolhida).** O app que já roda vigia as bordas e,
  enquanto o cursor está fora, segura os eventos do sistema e os manda adiante. Não muda o
  foco; Cmd+Tab e tecla Windows atravessam. Custa três implementações de captura e as
  permissões do Mac.
- **B. Reaproveitar a janela do Só teclado e mouse** (uma janela invisível em tela cheia que
  prende o cursor ao encostar na borda). Pouco código novo, mas rouba o foco a cada
  travessia, o Windows às vezes recusa trazê-la para a frente, o Cmd+Tab fica com o Mac, e no
  Wayland nem a borda é detectável. Descartada pelo anti-objetivo do foco.
- **C. Usar o Deskflow.** Custo zero, mas é outro app, com outro pareamento, só na rede local,
  fora das permissões e da área de transferência do rdesk. Descartada: o dono quer isso no
  rdesk.

## O que já existe e será aproveitado

- **Sessão de teclado e mouse sem imagem** (`crates/client/src/input_only.rs`,
  `connect_opts`): conexão sem vídeo e sem som, `InputEvent::MouseMoveBy`, `ReleaseAll`,
  sincronização das travas (`ExtClient::Locks`), troca Cmd/Ctrl, `refusal` (permissão de
  teclado e mouse e `Feature::RelativeMouse`). O gancho de teclado do Windows (`hook::Hook`)
  já pega tecla Windows e Alt+Tab.
- **Host segurando o cursor nas telas** (`crates/host/src/input.rs`, `move_by` e
  `keep_on_screens`, com `InputCmd::Screens`): o ponto natural para detectar "empurrou a
  borda". Onde o próprio sistema move o cursor (`Backend::mouse_rel` devolve `true`: Wayland),
  o host não sabe a posição.
- **Negociação de recursos** (`Feature` em `crates/proto/src/msg.rs`) e as extensões
  `ExtClient`/`ExtHost`: um host antigo recusa com aviso, como o Só teclado e mouse faz.
- **App sempre rodando na bandeja** (`crates/client/src/app/tray.rs`), que conhece este
  computador (`presence.rs`) e o host embutido ou o do serviço (`control.rs`, o pipe de
  `ipc.rs` no Windows).

## Decisões

Do dono:
- Caminho A.
- Ligar é manual, a partir de qualquer computador; ligado, o controle é compartilhado
  (quem foi tocado manda).
- Os três casos de uso acima, com Linux incluído (Ubuntu 22/24, Debian 13, Mint recente).
- A regra de sessões: primeiro "a mais nova assume, com aviso"; as sessões do grupo convivem
  com a sessão normal e entre si.

Minhas (podem ser revistas):
- Queda: o cursor volta na hora; o computador volta ao grupo sozinho quando a conexão
  voltar; o grupo sobrevive à queda de quem o ligou.
- Borda para um computador que quem manda não alcança: parede.
- Computador com agente de IA trabalhando: fora do grupo, com aviso.
- Arranjo único do grupo, salvo no computador que liga e enviado aos outros.
- Parar em qualquer um encerra o grupo; fechar o app tira só aquele computador.
- Ctrl+Alt+Esc devolve o controle ao teclado em uso, sem desligar o grupo.
- Entrada local nunca bloqueada; conflito resolvido por "os dois movem o mesmo cursor".
- Computador que não pode mandar entra só para receber, sem impedir o grupo.
- Em receptor Wayland, a volta pela borda é estimada somando os deslocamentos enviados; o
  atalho continua como garantia.

## Desenho técnico sugerido (o construtor pode refinar)

**Quem faz o quê.** Cada computador do grupo tem dois papéis possíveis:
- *Receptor*: o host, que já aplica teclado e mouse, ganha (1) um modo de grupo em que,
  ao receber um deslocamento que sairia da tela por uma borda, avisa o cliente em vez de só
  segurar o cursor ("empurrou a borda D na altura Y", com Y normalizado), e (2) a entrada
  posicionada: "o cursor chega pela borda D na altura Y" (um `MouseMove` absoluto na tela
  daquela borda resolve, mas a borda precisa ser a do *arranjo*, não a do monitor ativo).
- *Emissor*: o app da bandeja, com uma captura por sistema que, enquanto o cursor está "fora",
  esconde o cursor local, engole os eventos locais e os manda à sessão de teclado e mouse do
  computador onde o cursor está.

**Conexões.** Cada emissor mantém, enquanto o grupo dura, uma sessão de teclado e mouse
aberta com cada outro computador do grupo (a mesma de `input_only::connect_opts`, sem janela),
para a travessia ser imediata. Com 4–5 computadores isso dá até ~20 sessões leves; aceitável.
O host precisa aceitá-las fora da vaga única (`current` em `server.rs`), como descrito em
[Sessões ao mesmo tempo](#sessões-ao-mesmo-tempo); a injeção de entrada é uma só por
computador, então as sessões do grupo e a normal escrevem no mesmo injetor, e o
`ReleaseAll` de uma não pode soltar o que outra segura (o estado de teclas e botões presos
passa a ser por sessão).

**Avisar os outros que o grupo começou.** O emissor que liga manda, na sessão de teclado e
mouse, uma extensão nova com o grupo (computadores e arranjo). O host repassa ao app da
sessão do usuário (embutido: pelo `control`; serviço do Windows: um pedido novo no pipe, ou o
app pergunta periodicamente pelo `Status`). O app, se puder mandar, liga a própria captura e
abre as suas sessões **com a sua própria conta** — nada é concedido pelo pedido. Alternativa a
avaliar: passar pelo servidor (o app já fala com ele). O construtor escolhe; o requisito é que
o app de lá saiba do grupo em menos de ~1 s e que um pedido de grupo nunca abra acesso que a
conta de lá não tenha.

**Quem manda.** O emissor que vê entrada física local (não injetada pelo rdesk) enquanto não é
o dono do controle anuncia "eu mando" ao grupo; os demais, se tinham o cursor fora, o trazem
para casa (soltando tudo do outro lado com `ReleaseAll`). Entrada injetada pelo host do rdesk
não conta como física (Windows: `LLMHF_INJECTED`/`LLKHF_INJECTED`; Mac: fonte do evento;
X11: XTest) — sem isso um computador recebendo tomaria o controle sozinho.

**Arranjo e travessia.** Coordenadas do arranjo num plano comum (pontos lógicos, cada
computador com seus monitores na escala própria). O emissor calcula, a cada deslocamento, em
que computador e monitor o cursor está; para o computador de origem isso vem do próprio
sistema; para os outros, do aviso "empurrou a borda" do host (exato) ou da soma dos
deslocamentos (Wayland). Travessia direta entre dois remotos é decidida pelo emissor.

**Segurança das teclas.** Em toda saída de um computador (travessia, Ctrl+Alt+Esc, troca de
quem manda, queda, Parar): `ReleaseAll` lá e nenhuma tecla local ficando "meio apertada" aqui
(soltar só o que foi engolido).

**Protocolo.** Um `Feature` novo para o modo de grupo; mensagens novas em `ExtClient`/`ExtHost`
(entrar/sair do grupo com o arranjo; chegada pela borda; empurrou a borda; eu mando). Hosts
antigos ficam fora do grupo com aviso, como o Só teclado e mouse.

## Riscos

- **Quedas do iroh na troca de caminho** (investigação aberta): com o cursor do outro lado, uma
  queda vira o mouse travando. A volta automática cobre a segurança, não o incômodo; a
  reconexão precisa ser rápida e o grupo precisa sobreviver a ela.
- **macOS**: *Secure Input* (campos de senha) desliga o `CGEventTap` sem aviso; o app precisa
  perceber e devolver o controle. Permissões revogadas com o grupo ligado.
- **Windows**: ganchos de baixo nível têm limite de tempo (o sistema os remove se demoram); o
  trabalho pesado não pode ficar no gancho. UAC e tela de bloqueio no próprio emissor tiram o
  controle do app (aí ele só recebe, pelo serviço).
- **Wayland**: o portal pede consentimento por sessão; volta estimada pode errar por alguns
  pixels; aceleração do compositor pode distorcer a soma.
- **Escalas diferentes** (Retina vs. 100%) na altura proporcional e na velocidade do cursor.

## Testes

- Unidade: geometria do arranjo (lados deduzidos, travessia entre remotos, altura
  proporcional, monitores de tamanhos e escalas diferentes); detecção de "empurrou a borda" em
  `keep_on_screens`; estado de quem manda (toque local, queda, Ctrl+Alt+Esc, Parar) sempre
  terminando em `ReleaseAll`.
- Integração (como os testes de host/cliente existentes): grupo de dois hosts em processo,
  travessia de ida e volta, host antigo recusado, pedido de grupo que não concede acesso.
- Manual: os três casos de uso nos sistemas reais, incluindo Mint em X11 e Ubuntu 24.04 em
  Wayland.

## O que fica com o construtor

- Caminho do aviso de grupo até o app (host repassando vs. servidor).
- Nome final da ação e textos (português e inglês, como o resto do app).
- Detalhe das mensagens do protocolo e do formato do arranjo salvo.
- Ordem de implementação por sistema (sugestão: Mac e Windows primeiro, cobrem os casos 1 e 2;
  depois Linux X11; por último Wayland).
