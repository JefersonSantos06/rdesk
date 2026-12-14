# Agentes de IA (MCP)

Um **agente de IA** (o Claude Code, por exemplo) pode agir em computadores escolhidos por você: rodar comandos, abrir um terminal, ler e gravar arquivos, ver a tela, clicar e digitar. Serve, por exemplo, para reproduzir um problema numa VM de teste ou rodar os testes de um projeto em outro sistema.

Ele chega aos computadores pelo `rdesk mcp`, um servidor [MCP](https://modelcontextprotocol.io) que o próprio agente inicia, com uma **chave de agente** feita por você.

Nada disso vem ligado. Para um agente acessar um computador, três coisas precisam estar certas:

1. Uma **chave de agente** sua que inclua aquele computador.
2. **Agentes de IA ligados para aquele computador no servidor**, com um perfil de acesso. Quem liga é o dono ou um gestor dele.
3. **Agentes de IA permitidos no próprio computador**, em *Este computador → Segurança*.

## 1. Permitir agentes no computador

No computador que o agente vai usar, abra *Este computador → Segurança* e ligue **Permitir agentes de IA (MCP)**. Logo abaixo, escolha o máximo que um agente pode fazer ali:

- ver a tela;
- usar o teclado e o mouse;
- enviar e baixar arquivos;
- rodar comandos e abrir um terminal;
- abrir túneis de porta.

Isso vale seja o que for que o servidor permita. Um agente nunca usa a área de transferência, o som, reiniciar, bloquear ou o terminal de administrador. As outras opções da aba (o que as sessões podem fazer aqui, pedir permissão antes de cada sessão) valem também para os agentes.

Com o **cadeado extra** ligado, agentes são recusados: eles não podem dar a senha nem a chave SSH do computador.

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

Na lista de *Computadores*, abra **Gerenciar acesso** do computador e ligue **Permitir agentes de IA (MCP)**. Depois escolha o perfil que os agentes recebem ali. Ao ligar, o perfil começa em *só terminal*; troque se o agente precisar de mais, como ver a tela.

O diálogo também avisa quando o computador recusa agentes (passo 1 desligado) ou tem uma versão do rdesk que ainda não os conhece. Uma versão antiga sempre recusa sessões de agente.

O agente nunca recebe mais do que o perfil escolhido, nem mais do que **a pessoa dona da chave** tem naquele computador, nem mais do que o próprio computador permite.

## 3. Criar a chave de agente

Em *Configurações → Agentes de IA* (no app ou no celular), clique em **Nova chave…**:

- **Nome**: aparece no computador e nos registros (ex.: "testes do Claude Code").
- **Válida por**: de 1 a 365 dias.
- **Computadores**: os que ela pode acessar. Cada um mostra se os agentes estão ligados nele.
- **Grupos** (opcional): os grupos da página *Grupos* de que você é membro. A chave alcança todo computador compartilhado com o grupo, inclusive os que forem compartilhados depois, sem editar a chave. Se você sair do grupo, os computadores dele deixam de contar.

Escolha pelo menos um computador ou um grupo. Cada computador ainda precisa dos passos 1 e 2, seja escolhido um a um ou vindo de um grupo.

A chave (`rdagent_…`) aparece **uma vez só**. Copie-a. O servidor guarda só um resumo (hash) dela, então ninguém consegue vê-la de novo, nem um admin. Trate-a como uma senha. **Revogar** corta o acesso na hora e encerra as sessões que estiverem abertas com ela.

**Editar…** troca os computadores e os grupos de uma chave sem trocar a chave: o agente continua com a mesma configuração. Onde ela deixar de alcançar, as sessões abertas terminam na hora. O nome e a validade não mudam; para isso, crie outra chave. Um servidor antigo não oferece *Editar…*.

## 4. Dar a chave ao agente

O `rdesk mcp` lê a chave da variável de ambiente `RDESK_AGENT_KEY` ou de um arquivo (`RDESK_AGENT_KEY_FILE` ou `--key-file`). Ela **nunca** vai na linha de comando, onde outros programas do computador conseguiriam ler.

### Claude Code

```sh
claude mcp add --transport stdio --env RDESK_AGENT_KEY=rdagent_... rdesk -- rdesk mcp
```

No Windows, se o `rdesk` não estiver no PATH, use o caminho completo. A janela da chave nova já mostra o comando pronto, com o caminho certo:

```powershell
claude mcp add --transport stdio --env RDESK_AGENT_KEY=rdagent_... rdesk -- "C:\Program Files\rdesk\rdesk.exe" mcp
```

### `.mcp.json` de um projeto

Para um projeto (por exemplo, um repositório), deixe a chave numa variável de ambiente de quem usa, nunca no arquivo:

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

Ele vê só as ferramentas que algum computador da chave permite. Cada chamada confere de novo, no servidor e no computador, se aquele computador ainda permite aquilo.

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

## O que as pessoas veem

- **No computador**: a sessão do agente aparece em *Este computador* como qualquer outra, marcada como "agente de IA *nome* de *e-mail*", com **Desconectar**. Com *Pedir permissão antes de cada sessão* ligado (ou um perfil que pergunta antes), quem está lá precisa permitir o agente também.
- **Uma sessão por vez**: um agente nunca derruba uma pessoa. Se alguém estiver usando o computador, o agente recebe "em uso". Já a própria pessoa dona da chave, ao conectar, substitui o agente dela.
- **Registros**: o servidor guarda no registro de auditoria cada chave criada e revogada, cada sessão pedida (e recusada) e cada ação do agente. O computador registra o que vê: comandos rodados, arquivos lidos e gravados, telas vistas, teclas e cliques.

## Segurança

- **Desligado por padrão**, dos dois lados: o servidor só emite tíquetes de agente para um computador com agentes ligados e um perfil escolhido. O computador recusa agentes enquanto o interruptor dele estiver desligado, mesmo com um tíquete válido.
- **Mínimo de permissões**: o agente recebe o que estiver ao mesmo tempo no perfil de agente do computador, no acesso da pessoa dona da chave, no limite do próprio computador e entre o que um agente pode fazer. Nunca recebe área de transferência, som, reiniciar, bloquear, tela preta ou terminal de administrador.
- **Prazo**: a chave expira (no máximo em um ano). Cada tíquete de agente vale no máximo 1 hora e nunca passa do fim da chave. Revogar a chave, tirar o acesso da pessoa ou desligar os agentes no computador derruba as sessões na hora. O mesmo vale para um computador que a chave deixa de cobrir: tirado da lista dela, grupo desvinculado da chave, computador descompartilhado do grupo ou dono da chave saindo do grupo.
- **Recusa no computador**: o tíquete leva a marca de agente, e o computador aplica o limite dele e recusa agentes com o interruptor desligado ou com o cadeado extra ligado. Um rdesk antigo, que não conhece agentes, recusa a sessão em vez de tratá-la como uma sessão comum.
- **Chave guardada só como hash**, mostrada uma vez, lida só do ambiente ou de um arquivo.
- **Auditoria** dos dois lados, sempre como "agente *nome* de *usuário*". Criar, editar e revogar uma chave também ficam registrados, com os computadores e grupos dela.

## Problemas comuns

- **"AI agents are off for this computer"**: ligue os agentes em *Gerenciar acesso* (passo 2).
- **"this computer does not accept AI agents"**: ligue em *Este computador → Segurança*, no próprio computador (passo 1).
- **"does not know AI agents: it must be updated"**: atualize o rdesk daquele computador.
- **"this agent key is not valid"**: a chave expirou ou foi revogada. Crie outra.
- **"does not reach a computer called …"** ou **"this agent key is not for this computer"**: o computador não está na chave nem num grupo dela (ou você saiu do grupo). Use *Editar…* na chave.
- **"in use by …"**: alguém está usando o computador. Espere a sessão terminar.
- **Não conecta e o computador pergunta antes**: alguém precisa permitir lá. Sem resposta, o agente desiste depois de 2 minutos.
