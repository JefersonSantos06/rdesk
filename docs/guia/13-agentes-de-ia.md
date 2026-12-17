# Agentes de IA (MCP)

Um **agente de IA** (o Claude Code, por exemplo) pode agir em computadores escolhidos por você: rodar comandos, abrir um terminal, ler e gravar arquivos, ver a tela, clicar e digitar. Serve, por exemplo, para reproduzir um problema numa VM de teste ou rodar os testes de um projeto em outro sistema.

Ele chega aos computadores pelo `rdesk mcp`, um servidor [MCP](https://modelcontextprotocol.io) que o próprio agente inicia, com uma **chave de agente** feita por você. Funciona com qualquer cliente MCP: Claude Code, Codex, Cursor, Gemini CLI, Claude Desktop e outros.

Nada disso vem ligado. Para um agente acessar um computador, três coisas precisam estar certas:

1. Uma **chave de agente** sua que inclua aquele computador.
2. **Agentes de IA ligados para aquele computador no servidor**, com um perfil de acesso. Quem liga é o dono ou um gestor dele.
3. **Agentes de IA permitidos no próprio computador**, em *Este computador → Segurança*.

## Em resumo: tudo pela tela da chave

Em *Configurações → Agentes de IA*, no computador onde o agente vai rodar:

1. **Nova chave…**: escolha os computadores (ou grupos). Nos computadores que você gerencia e onde os agentes estão desligados, salvar a chave já os liga no servidor (item 2), com o perfil que você escolher no próprio formulário.
2. Debaixo de cada chave aparece o que ainda falta em cada computador. Quando falta o item 3, **Ligar nele** liga os agentes no próprio computador sem você ir até ele. Isso acontece por uma sessão curta, e o host não reinicia. O botão aparece quando o computador está online e seu acesso a ele inclui a tela, o teclado e o mouse e o terminal (o que bastaria para fazer o mesmo à mão).
3. **Usar neste computador** guarda a chave aqui. A partir daí, qualquer cliente MCP neste computador só precisa iniciar `rdesk mcp`, sem chave nenhuma na configuração. **Adicionar ao Claude Code** faz isso com um clique, se o Claude Code estiver instalado. Para os outros clientes, copie a configuração em *Outros clientes MCP*.

A configuração do MCP só é necessária no computador onde o agente roda. Os computadores que ele acessa precisam apenas dos itens 2 e 3.

Quando um computador passa a aceitar agentes, o `rdesk mcp` avisa o cliente que as ferramentas mudaram (`tools/list_changed`), e elas aparecem sem reconectar. Num cliente que ignore esse aviso, reconecte o servidor MCP (no Claude Code: `/mcp` → *Reconnect*).

## 1. Permitir agentes no computador

No computador que o agente vai usar, abra *Este computador → Segurança* e ligue **Permitir agentes de IA (MCP)**. Ou ligue de longe, com **Ligar nele** na tela da chave (veja acima). Logo abaixo do interruptor, escolha o máximo que um agente pode fazer ali:

- ver a tela;
- usar o teclado e o mouse;
- enviar e baixar arquivos;
- rodar comandos e abrir um terminal;
- abrir túneis de porta.

Isso vale seja o que for que o servidor permita. Um agente nunca usa a área de transferência, o som, reiniciar, bloquear ou o terminal de administrador. As outras opções da aba (o que as sessões podem fazer aqui, pedir permissão antes de cada sessão) valem também para os agentes.

Com o **cadeado extra** ligado, agentes são recusados: eles não podem dar a senha nem a chave SSH do computador.

**Ligar nele** usa uma sessão sua com o computador, que aparece lá como qualquer outra e fica no registro ("*você* ligou os agentes de IA aqui"). Se o computador pergunta antes de cada sessão, a pessoa lá precisa aceitar. O computador só aceita o pedido de uma pessoa (nunca de um agente) cuja sessão tenha a tela, o teclado e o mouse e o terminal. A mudança vale na hora e fica gravada no `host.toml`.

No `host.toml`, a mesma coisa fica assim:

```toml
[agents]
allow = true      # padrão: false
screen = true
input = true
files = true
terminal = true
tunnel = true
```

## 2. Ligar agentes no servidor

Salvar uma chave já liga os agentes nos computadores dela que você gerencia, com o perfil escolhido no formulário (o padrão é *só terminal*). Onde eles já estão ligados, o perfil não muda.

Para mudar depois, ou num computador que outra pessoa gerencia, abra **Gerenciar acesso** do computador na lista de *Computadores* e ligue **Permitir agentes de IA (MCP)**. Depois escolha o perfil que os agentes recebem ali. Ao ligar, o perfil começa em *só terminal*; troque se o agente precisar de mais, como ver a tela.

O diálogo também avisa quando o computador recusa agentes (passo 1 desligado) ou tem uma versão do rdesk que ainda não os conhece. Uma versão antiga sempre recusa sessões de agente.

O agente nunca recebe mais do que o perfil escolhido, nem mais do que **a pessoa dona da chave** tem naquele computador, nem mais do que o próprio computador permite.

## 3. Criar a chave de agente

Em *Configurações → Agentes de IA* (no app ou no celular), clique em **Nova chave…**:

- **Nome**: aparece no computador e nos registros (ex.: "testes do Claude Code").
- **Válida por**: de 1 a 365 dias.
- **Computadores**: os que ela pode acessar. Cada um mostra se já está pronto, se salvar a chave liga os agentes nele, ou o que ainda falta.
- **Grupos** (opcional): os grupos da página *Grupos* de que você é membro. A chave alcança todo computador compartilhado com o grupo, inclusive os que forem compartilhados depois, sem editar a chave. Se você sair do grupo, os computadores dele deixam de contar.

Escolha pelo menos um computador ou um grupo. Cada computador ainda precisa dos passos 1 e 2, seja escolhido um a um ou vindo de um grupo. A lista das chaves mostra, debaixo de cada uma, em quais computadores os agentes já entram e o que falta nos outros.

A chave (`rdagent_…`) aparece **uma vez só**. Clique em **Usar neste computador** para guardá-la aqui, ou copie-a para usar em outro computador. O servidor guarda só um resumo (hash) dela, então ninguém consegue vê-la de novo, nem um admin. Trate-a como uma senha. **Revogar** corta o acesso na hora e encerra as sessões que estiverem abertas com ela.

**Editar…** troca os computadores e os grupos de uma chave sem trocar a chave: o agente continua com a mesma configuração. Onde ela deixar de alcançar, as sessões abertas terminam na hora. O nome e a validade não mudam; para isso, crie outra chave. Um servidor antigo não oferece *Editar…*.

## 4. Dar a chave ao agente

O `rdesk mcp` procura a chave, nesta ordem:

1. na variável de ambiente `RDESK_AGENT_KEY`;
2. num arquivo indicado por `--key-file` ou `RDESK_AGENT_KEY_FILE`;
3. na chave guardada neste computador com **Usar neste computador** (o arquivo `agent.key` na pasta de configuração do rdesk, legível só pelo seu usuário).

Ela **nunca** vai na linha de comando, onde outros programas do computador conseguiriam ler.

### Com a chave guardada neste computador

O comando é o próprio app com o argumento `mcp`. A tela da chave mostra a configuração pronta, com o caminho certo. Por exemplo, no Claude Code (o botão **Adicionar ao Claude Code** roda isto):

```sh
claude mcp add rdesk --scope user -- rdesk mcp
```

Claude Desktop, Cursor, Gemini CLI ou o `.mcp.json` de um projeto:

```json
{
  "mcpServers": {
    "rdesk": { "command": "rdesk", "args": ["mcp"] }
  }
}
```

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.rdesk]
command = "rdesk"
args = ["mcp"]
```

### Com a chave numa variável de ambiente (outro computador)

Num computador onde a chave não está guardada, passe-a pelo ambiente. No Claude Code:

```sh
claude mcp add rdesk --transport stdio --env RDESK_AGENT_KEY=rdagent_... -- rdesk mcp
```

No Windows, se o `rdesk` não estiver no PATH, use o caminho completo. A janela da chave nova mostra o comando pronto, com o caminho certo, em *Para um agente em outro computador*:

```powershell
claude mcp add rdesk --transport stdio --env RDESK_AGENT_KEY=rdagent_... -- "C:\Program Files\rdesk\rdesk.exe" mcp
```

Num `.mcp.json` de projeto (por exemplo, num repositório), deixe a chave numa variável de ambiente de quem usa, nunca no arquivo:

```json
{
  "mcpServers": {
    "rdesk": {
      "command": "rdesk",
      "args": ["mcp"],
      "env": { "RDESK_AGENT_KEY": "${RDESK_AGENT_KEY}" }
    }
  }
}
```

### Outro servidor

A chave já diz qual é o servidor. Use `rdesk mcp --server https://outro-endereco` só se o endereço do servidor tiver mudado.

## O que o agente pode fazer

Ele vê só as ferramentas que algum computador da chave permite. Quando isso muda (um computador ligado para agentes, outro incluído na chave), o `rdesk mcp` avisa o cliente para buscar a lista de novo: na próxima chamada, ou em até meio minuto. Cada chamada confere de novo, no servidor e no computador, se aquele computador ainda permite aquilo.

| Ferramenta | O que faz | Precisa de |
|---|---|---|
| `list_computers` | os computadores da chave: online, sistema, o que agentes podem fazer em cada um, se pergunta antes | — |
| `run_command` | roda um comando e devolve a saída, os erros e o código de saída. No Windows roda no PowerShell; nos outros, no bash. É interrompido depois de `timeout_secs` (padrão 120 s, no máximo 1 h) | terminal |
| `shell_open`, `shell_send`, `shell_read`, `shell_close` | um terminal interativo, que sobrevive a uma queda da conexão | terminal |
| `list_files`, `read_file`, `download_file` | listar pastas, ler um arquivo de texto, copiar um arquivo de lá para cá | baixar arquivos |
| `write_file`, `upload_file` | gravar um texto num arquivo de lá, copiar um arquivo daqui para lá. Só substitui um arquivo existente com `overwrite` | enviar arquivos |
| `screenshot` | uma imagem da tela (no máximo 1280 pixels) | ver a tela |
| `click`, `move_mouse`, `scroll`, `type_text`, `press_keys` | mouse e teclado. As coordenadas são em pixels da última captura | teclado e mouse |
| `open_tunnel` | uma porta daqui leva a uma porta que o computador alcança | túneis |

Os comandos e o terminal rodam como a pessoa conectada no computador, como no terminal comum do rdesk.

Num **Windows 7** (o `rdesk-host` para Windows 7, em máquinas virtuais) não há terminal interativo: `shell_open` responde que o Windows 7 não tem terminal, e o agente usa `run_command`, que roda no PowerShell da VM (2.0, ou 5.1 com o WMF 5.1 instalado).

## O que as pessoas veem

- **No computador**: a sessão do agente aparece em *Este computador* como qualquer outra, marcada como "agente de IA *nome* de *e-mail*", com **Desconectar**. Com *Pedir permissão antes de cada sessão* ligado (ou um perfil que pergunta antes), quem está lá precisa permitir o agente também.
- **Uma sessão por vez**: um agente nunca derruba uma pessoa. Se alguém estiver usando o computador, o agente recebe "em uso". Já a própria pessoa dona da chave, ao conectar, substitui o agente dela.
- **Registros**: o servidor guarda no registro de auditoria cada chave criada e revogada, cada sessão pedida (e recusada) e cada ação do agente. O computador registra o que vê: comandos rodados, arquivos lidos e gravados, telas vistas, teclas e cliques.

## Segurança

- **Desligado por padrão**, dos dois lados: o servidor só emite tíquetes de agente para um computador com agentes ligados e um perfil escolhido. O computador recusa agentes enquanto o interruptor dele estiver desligado, mesmo com um tíquete válido.
- **Mínimo de permissões**: o agente recebe o que estiver ao mesmo tempo no perfil de agente do computador, no acesso da pessoa dona da chave, no limite do próprio computador e entre o que um agente pode fazer. Nunca recebe área de transferência, som, reiniciar, bloquear, tela preta ou terminal de administrador.
- **Prazo**: a chave expira (no máximo em um ano). Cada tíquete de agente vale no máximo 1 hora e nunca passa do fim da chave. Revogar a chave, tirar o acesso da pessoa ou desligar os agentes no computador derruba as sessões na hora. O mesmo vale para um computador que a chave deixa de cobrir: tirado da lista dela, grupo desvinculado da chave, computador descompartilhado do grupo ou dono da chave saindo do grupo.
- **Recusa no computador**: o tíquete leva a marca de agente, e o computador aplica o limite dele e recusa agentes com o interruptor desligado ou com o cadeado extra ligado. Um rdesk antigo, que não conhece agentes, recusa a sessão em vez de tratá-la como uma sessão comum.
- **Chave guardada só como hash** no servidor e mostrada uma vez. O `rdesk mcp` a lê só do ambiente ou de um arquivo. Guardada neste computador, ela fica num arquivo legível só pelo seu usuário; **Esquecer a chave** apaga esse arquivo.
- **Ligar de longe não dá mais poder a ninguém**: só uma pessoa cuja sessão já teria como mudar o interruptor à mão (tela, teclado e mouse, terminal) pode usá-lo, e um agente nunca pode.
- **Auditoria** dos dois lados, sempre como "agente *nome* de *usuário*". Criar, editar e revogar uma chave também ficam registrados, com os computadores e grupos dela.

## Problemas comuns

- **"AI agents are off for this computer"**: edite e salve a chave (liga nos computadores que você gerencia) ou ligue os agentes em *Gerenciar acesso* (passo 2).
- **"this computer does not accept AI agents"**: use **Ligar nele** na tela da chave, ou ligue em *Este computador → Segurança*, no próprio computador (passo 1).
- **"no agent key"**: clique em **Usar neste computador** ao criar a chave, ou passe-a por `RDESK_AGENT_KEY`.
- **Só aparece `list_computers`**: nenhum computador da chave aceita agentes ainda. A lista da chave mostra o que falta. Depois de ligar, as ferramentas aparecem sozinhas (ou reconecte o servidor MCP, num cliente que ignore o aviso).
- **"does not know AI agents: it must be updated"**: atualize o rdesk daquele computador.
- **"this agent key is not valid"**: a chave expirou ou foi revogada. Crie outra.
- **"does not reach a computer called …"** ou **"this agent key is not for this computer"**: o computador não está na chave nem num grupo dela (ou você saiu do grupo). Use *Editar…* na chave.
- **"in use by …"**: alguém está usando o computador. Espere a sessão terminar.
- **Não conecta e o computador pergunta antes**: alguém precisa permitir lá. Sem resposta, o agente desiste depois de 2 minutos.
