# Teclado e mouse compartilhados: o que ficou para depois

Data: 2026-12-16. Reúne o que os planos 1–4 do grupo de teclado e mouse
([desenho](specs/2026-12-15-teclado-mouse-compartilhado-design.md)) e a mudança "a sessão mais
nova assume" ([desenho](specs/2026-12-15-sessao-mais-nova-assume-design.md)) deixaram de fora,
sem testar ou para depois. Os registros de cada plano foram apagados ao terminar; esta é a lista.

## Fora de propósito (projetos futuros)

- Próximas fases de "integrar várias máquinas": arrastar arquivos pela borda e mandar janelas.
- Duas pessoas vendo a mesma tela ao mesmo tempo (reforma do host: vaga única, captura por
  sessão, tela preta, bloqueio e autorização pensados para uma pessoa).
- Mantidos como estão, por decisão na revisão do plano 3:
  - no Mac, gestos e teclas de mídia continuam agindo localmente com o cursor fora, e o
    Caps Lock alterna localmente;
  - tela de toque, caneta, máquina virtual e RDP;
  - rolagem natural;
  - o menu Iniciar pode cobrir o cursor escondido;
  - teclas sem mapeamento ficam neste computador.

## Testes à mão nos computadores reais (nenhum feito)

- Plano 1: a barra de aviso do Windows com os nomes do grupo.
- Plano 3:
  1. Windows → Mac (Mac à direita): atravessar e voltar, na mesma altura proporcional e no
     mesmo app.
  2. Mac → Windows: a primeira vez pede permissões; com "trocar Cmd e Ctrl", Cmd+C no Mac copia
     no Windows; a tecla Windows e Alt+Tab chegam lá.
  3. Pegar o controle de volta: Ctrl+Option+Esc no Mac; um campo de senha no Mac (com aviso);
     Win+L no Windows (com aviso, sem tecla presa); o Terminal do Mac com "Secure Keyboard
     Entry".
  4. Rolagem: os dois sentidos e a horizontal iguais aos locais.
  5. Sair pela bandeja com o cursor fora: o cursor reaparece e mexe neste computador.
- Plano 4:
  1. Mint (X11) → Windows: atravessar, Super e Alt+Tab, Ctrl segurado enquanto atravessa.
  2. Ubuntu 24.04 (Wayland) → Mac: permitir e recusar no diálogo do sistema, voltar.
  3. Ubuntu 22.04 (Wayland): diz que só recebe (GNOME 45; numa sessão Xorg funciona).
  4. Mac empurrando a borda de fora do Ubuntu: quem comanda não muda.
  5. Tela bloqueada: o ponteiro volta para casa e atravessar funciona depois de desbloquear.
  6. Ubuntu 24.04, plugar um monitor ou rearrumar as telas: atravessar continua funcionando;
     a barra de cima, o canto quente e o dock continuam normais.
  7. KDE: nunca testado.
- A captura do Mac (plano 3) nunca rodou fora da CI; o Wayland (plano 4) nunca rodou contra
  um portal de verdade.

## Pendências pequenas

### Sessão mais nova assume

- Assumir de outro aparelho seu registra "Ana assumiu no lugar de Ana".
- Sem servidor (senha ou chave do computador), o nome no aviso é o do computador cliente e
  não é validado.
- O rótulo do agente vem no idioma do host, dentro da frase no idioma do cliente.

### Plano 1: protocolo e host

- O pedido de consentimento e o registro de acesso mostram as permissões do login, sem dizer
  "grupo"; o token de reconexão não guarda o tipo de sessão (corrigir os dois juntos).
- As recusas "sem teclado e mouse" e "agente" chegam ao cliente como "a pessoa no computador
  não permitiu".
- Duas sessões normais seguidas compartilham o mesmo dono de teclas (já existia; janela mínima).
- Não há limite de membros por grupo.
- Quem está na sessão normal não é avisado quando alguém entra no grupo.
- Sem teste de ponta a ponta para sessões do grupo: revogação de acesso, desligamento, agente
  assumindo e derrubando o grupo, recusa de terminal, arquivos e imagem.
- Três comentários de documentação presos ao item errado.

### Plano 2: coordenador e app

- O correio de um grupo em andamento é aceito de qualquer sessão de grupo: o id é difícil de
  adivinhar, mas não é verificado.
- Uma janela de microssegundos em que uma tecla pode chegar depois do "soltar tudo".
- Os nomes dos computadores vêm da mensagem, não da lista de Computadores.
- "Agora não" não é lembrado: cada reconexão pergunta de novo.
- O encaixe das caixas (40 unidades, menos de 4 pontos na tela) é pequeno demais para se notar.
- Cada sessão de grupo lista os monitores a cada 2 s, o que pesa na captura.
- "Começar" sem nenhum outro computador colocado não faz nada e não avisa.
- A bandeja lista como participantes membros que estão fora do grupo.
- Um "eu mando agora" perdido não é reenviado.
- Algumas cópias feitas a cada quadro; um comentário no lugar errado em `control.rs`.

### Plano 3: captura no Windows e no Mac

- Quando a travessia é recusada (campo de senha, janela de administrador), nada é dito na hora.
- Mac: movimentos finos do trackpad são arredondados para zero; parar logo após começar pode
  travar; uma falha ao criar a thread de vigia deixa o tap ativo; "Permitir…" não faz nada
  visível depois de uma recusa.
- Windows: depois da tela de bloqueio, o cursor volta ao centro e não ao ponto de onde saiu.
- Fechar o app não espera a captura parar.
- As mensagens de erro da captura só existem em inglês.
- Um comentário desatualizado em `capture/mod.rs`.

### Plano 4: captura no Linux

- Com o cursor fora, o X11 repassa como digitação da pessoa a entrada injetada por uma sessão
  rdesk comum aberta ao mesmo tempo.
- As bordas do X11 falham com dispositivos de posição absoluta (mesa digitalizadora, tela de
  toque, ponteiro de máquina virtual).
- O ponto de estacionamento do X11 não é recalculado se o monitor muda com o cursor fora.
- `wayland::open()` pode travar a tela do app por até 2 s ao iniciar o grupo, e 2 s pode ser
  pouco para um portal que ainda está iniciando.
- Parar o grupo com o diálogo do portal aberto deixa o diálogo na tela.
- Quando o X11 não consegue pegar o teclado, o cursor remoto dá um pulo rápido antes de voltar.

## Som na Mesa

### Testes à mão nos computadores reais (nenhum feito)

1. Mac → Casa: marcar a Casa em "Ouvir aqui" e ouvir o Mac nos fones ligados na Casa (o caso
   que motivou isto).
2. Linux 22.04 (PulseAudio) → Casa.
3. Linux 24.04 (PipeWire) → Casa.
4. Casa → Mac: marcar o Mac e ouvir a Casa nele.
5. Um Mac com macOS 12: a página Mesa mostra "Sem som: precisa do macOS 13" e o app abre
   normalmente.
6. Uma janela de acesso ao Mac agora toca o som dele também (antes era mudo).

A captura do Mac nunca rodou num Mac de verdade: só foi conferida pelo compilador, e a CI
confere a ligação fraca do ScreenCaptureKit.

### Para conferir antes do merge

- Linux no Docker: clippy, a bateria completa (uma rodada anterior morreu com "Bus error", sem
  saber em qual teste), o teste de captura contra um PulseAudio de mentira, e `readelf -d` sem
  nenhuma biblioteca pulse no binário.
- Mac na CI: compilar, ligar e a checagem do otool de que o ScreenCaptureKit ficou fraco.

### Atualização

- `rdesk update` instala com `dpkg -i`, que não instala dependências novas. Esta versão não
  ganhou nenhuma (o PulseAudio é carregado na hora), mas uma versão futura que ganhar uma
  deixa o computador sem abrir o rdesk. Trocar por `apt-get install ./arquivo.deb`.

### Pendências pequenas

Comportamento:
- Duas escolhas de quem ouve feitas no mesmo instante podem nunca chegar a um acordo (mesmo
  `seq`); desempatar por `(seq, at)`. Tirar o ouvinte numa troca de arranjo mantém o `seq`.
- Uma escolha de quem ouve que cita um computador que só um arranjo mais novo tem se perde se
  chegar antes desse arranjo.
- "Ouvindo" diz que sim mesmo quando os alto-falantes não abriram.
- Abrir os alto-falantes trava por um instante uma thread do runtime daquele computador.
- O botão de "Ouvir aqui" pode mostrar o valor antigo por um quadro depois do clique; no mesmo
  quadro, um clique em Ouvir aqui ganha de um arrasto.
- O Mac não diz na própria página Mesa por que não manda som (só a página de quem ouve diz).
- O convite para entrar num grupo fala só de teclado e mouse, mas aceitar agora também deixa
  esse grupo ouvir o som deste computador quando a conta tem permissão de som aqui.
- Cada reconexão anota "está ouvindo"/"parou de ouvir" no registro e reabre a barra de aviso
  do Windows; uma captura que termina logo de cara reabre em laço, anotando a cada volta.
- Uma sessão abortada não anota "parou de ouvir" (o estado fica certo).
- Windows: um app mais antigo que o serviço não lê o estado enquanto houver uma mensagem
  "quem ouve" entre as 16 últimas (curto: o app reinicia em até 60 s depois de atualizar).
- Linux: perder a conexão com o PulseAudio encerra a captura em silêncio, sem motivo; se o
  servidor parar de mandar dados, a thread fica presa na leitura; o monitor padrão é escolhido
  só ao abrir; manda pacotes de silêncio o tempo todo (o Windows fica quieto); não reconhece
  `PULSE_RUNTIME_PATH` nem o `default-server` do `client.conf`, e `PULSE_SERVER=` vazio conta
  como definido; o codificador é criado depois de avisar que a captura começou.
- Mac: nenhuma saída de tela registrada, então o sistema anota "stream output NOT found" a cada
  quadro.
- Os erros ao começar a captura chegam a quem ouve só em inglês (igual Windows e Linux).
- Salvar quem ouve pela página ignora erros sem avisar.

Código e testes:
- Faltam testes: a decodificação de áudio do Mac; a posição no protocolo de `GroupSound` e
  `Listen`; o filtro de ouvinte velho em `Panel::open`, Tirar limpando, os cliques do botão,
  `start` aplicando o que ouviu antes de entrar; `mail(Listen None)`, entrar sem ouvinte e
  escolher depois do fim; o caminho que salva no `poll` (só a regra está testada).
- `state()` segura a trava do coordenador enquanto pega outras e monta textos; o som pega uma
  trava a cada pacote; `Announce` aninha duas travas.
- `Shared` guarda um `OnceLock<Weak<Server>>`; o laço de `try_send` repete o do Windows; o
  `poll` clona a mensagem para montar uma `Decision`; o teste de `group_label` depende de
  nenhum outro teste trocar o idioma; `group_sound.rs` deixa uma fonte de som global.
