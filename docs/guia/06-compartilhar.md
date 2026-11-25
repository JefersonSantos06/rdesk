# 6. Compartilhar

Todo computador cadastrado tem um **dono** (quem cadastrou, ou quem aprovou a entrada
dele). O dono decide quem mais pode acessar.

## Gerenciar acesso

1. Em **Computadores**, selecione o computador.
2. No painel, em **Quem tem acesso**, clique em **Gerenciar acesso**.
3. Escolha uma das três opções:

| Opção | Quem acessa |
|---|---|
| **Só eu** | você e os seus gestores. A lista de pessoas e grupos fica guardada, mas não vale. |
| **Pessoas e grupos** | você, os gestores e quem estiver na lista, cada um com o seu perfil de acesso. |
| **Todos do servidor** | todo mundo com conta no servidor, com o perfil escolhido em **Todos recebem** (controle total, se ninguém mudar). |

4. Em **Pessoas e grupos**, digite no campo **Adicionar pessoa ou grupo** e clique no
   resultado (só aparecem pessoas com conta no servidor e grupos que existem). Para cada um,
   escolha no menu ao lado:
   - o **perfil de acesso** (veja abaixo). Passe o mouse sobre um perfil para ver o que ele
     permite;
   - **por quanto tempo**: *sem prazo*, *por 1 hora*, *1 dia*, *7 dias* ou *30 dias*. Quando
     o prazo acaba, o compartilhamento some e a sessão de quem estiver conectado cai;
   - **controle total e pode gerenciar** (só o dono vê esta opção): vira **gestor**.

   O **X** tira a pessoa ou o grupo da lista.
5. **Salvar**. Se a mudança tira acesso de alguém, o diálogo avisa antes.

Tirar ou diminuir o acesso de alguém vale **na hora**: se a pessoa estiver conectada, a
sessão cai.

Quem está em vários lugares (por exemplo, numa pessoa e num grupo) fica com a soma das
permissões.

## Perfis de acesso

Um perfil diz o que a pessoa pode fazer no computador. Há quatro prontos:

- **Controle total**: tudo (tela, teclado e mouse, área de transferência, arquivos nos dois
  sentidos, terminal, terminal como administrador, túneis, som, reiniciar, bloquear, tela
  preta);
- **Só visualizar**: a tela e o som;
- **Só arquivos**: copiar arquivos dele e enviar para ele, sem a tela;
- **Só terminal**: um terminal, sem a tela.

Os **admins do servidor** criam outros em **Admin → Perfis de acesso → Novo perfil**,
marcando cada permissão (ex.: "Suporte": ver, teclado e mouse e área de transferência, sem
arquivos nem terminal). Um perfil também pode:

- **perguntar a quem está no computador** antes de cada sessão. Se ninguém responder, ou
  se o computador estiver bloqueado, a sessão não começa;
- valer **só em alguns horários**: dias da semana, das 08:00 às 18:00, num fuso. Fora do
  horário a pessoa não conecta, e quem estiver conectado cai quando o horário acaba.

Mudar um perfil muda o acesso de todos que o receberam. Só dá para excluir um perfil que
nenhum compartilhamento usa.

Um computador com uma versão do rdesk **anterior aos perfis** só entende os quatro prontos.
Nele, um perfil personalizado vale o que couber sem dar nada a mais. Um perfil que pergunta
antes não vale nele até ser atualizado.

## Gestores

Gestores são pessoas de confiança do dono. Eles têm **controle total** e também podem
compartilhar, renomear e ver o histórico. Só o **dono** escolhe os gestores (opção
*controle total e pode gerenciar*) e só ele pode **descadastrar** o computador.

## Grupos

Em vez de adicionar pessoa por pessoa em cada computador, crie um grupo (ex.: "Família",
"Suporte") e compartilhe com ele.

1. **Grupos** (barra lateral) → **Novo grupo** → nome → **Criar**. Quem cria vira
   **administrador do grupo**.
2. Selecione o grupo e abra a aba **Membros**. Em **Adicionar uma pessoa**, digite o nome ou
   e-mail e clique em **Adicionar**. Em **Entra como**, escolha o que ela pode fazer no grupo.
3. No **⋯** de cada membro: **O que pode fazer no grupo…** e **Remover do grupo…**.
4. Para renomear, clique no lápis ao lado do nome do grupo.
5. **Sair do grupo** e **Excluir grupo…** ficam no fim da página.

### O que cada membro pode fazer no grupo

Todo membro usa os computadores compartilhados com o grupo. Além disso, cada um pode ter
permissões para cuidar do grupo:

| Permissão | O que deixa fazer |
|---|---|
| adicionar pessoas | colocar gente no grupo |
| remover pessoas | tirar gente do grupo |
| mudar o que os membros podem fazer | dar ou tirar estas permissões de outros membros |
| adicionar computadores | colocar no grupo computadores que **a própria pessoa gerencia**, e mudar o perfil do grupo neles |
| remover computadores | tirar computadores do grupo |
| renomear o grupo | mudar o nome |
| excluir o grupo | apagar o grupo |

Atalhos: **administrador** tem todas; **gerencia pessoas** adiciona e remove pessoas;
**gerencia computadores** adiciona e remove computadores; **membro** não tem nenhuma.

Ninguém dá a outro uma permissão que não tem, nem muda ou remove alguém que pode mais que
ele. Todo grupo mantém pelo menos um administrador. Os admins do servidor podem tudo em
qualquer grupo, menos colocar nele computadores que não gerenciam.

### Os computadores do grupo

A aba **Computadores** do grupo (a primeira) mostra tudo o que está compartilhado com ele,
num lugar só: quem está online, de quem é cada um, o perfil que o grupo tem lá e até quando.
**Conectar** e o botão de terminal abrem a sessão dali mesmo.

Quem pode **adicionar computadores** vê **Adicionar computador…**: escolhe um computador que
gerencia, o perfil e por quanto tempo. Se o computador estiver em **Só eu**, ele passa para
**Pessoas e grupos** (o diálogo avisa). No **⋯** de cada computador há **Acesso do grupo…**
e **Tirar do grupo**. Também dá para compartilhar pelo **Gerenciar acesso** do computador.

Um computador marcado **privado** guarda o compartilhamento, mas o grupo não acessa enquanto
ele estiver em **Só eu**. Só quem o gerencia, ou pode tirar computadores do grupo, o vê
nessa lista.

Quem entra no grupo ganha o acesso; quem sai perde na hora. Excluir um grupo tira o acesso
que ele dava aos membros.

## Aprovar computadores que pediram para entrar

Quando alguém instala o rdesk num computador com o **seu e-mail** como dono
([cenário D](04-cenarios.md#d-só-ser-acessado-sem-conta-nele)), aparece no topo de
**Computadores** o aviso **"N computadores aguardam sua aprovação"**.

1. Clique em **Revisar**.
2. Para cada pedido aparecem o nome, o sistema, o **código** e quando foi pedido. Confira
   com quem está no computador se o código é o mesmo que aparece lá.
3. **Aprovar…** → escolha o nome e quem pode ver → **Aprovar**. O computador vira seu e
   aparece online em segundos.
4. Ou **Recusar…**: ele fica recusado por 30 dias.

Admins do servidor também veem os pedidos feitos **sem** e-mail de dono.

## Histórico

Selecione um computador seu (ou de que você é gestor): o painel mostra as **sessões
recentes**. **Histórico completo** mostra quem acessou, quando, por quanto tempo e com
qual nível. Os admins do servidor também podem ver.

## Renomear e descadastrar

- **Renomear**: o lápis ao lado do nome no painel (ou **F2**).
- **Descadastrar** (só o dono): no painel, **Avançado → Descadastrar do servidor…**. O
  computador sai do servidor: ninguém mais chega a ele por lá, e o compartilhamento se
  perde. Para voltar, cadastre de novo pelo próprio computador.

## Quem vê com quem está compartilhado

Todos que podem acessar um computador veem, no painel, o dono, os gestores e com quem
ele está compartilhado. Só o dono e os gestores mudam isso.

## No próprio computador

O computador em que o app está aberto aparece sempre **no topo** da lista, com o selo
**Este computador**, mesmo que outra conta o tenha cadastrado e não o tenha compartilhado
com você. Ali você vê o dono e com quem ele está compartilhado (também na página
**Este computador**). Também pode **gerenciá-lo**: compartilhar com pessoas ou grupos,
renomear, ver o histórico e descadastrar. Antes, o sistema confirma um administrador:
no Windows o rdesk abre de novo como administrador, e no macOS e no Linux o sistema pede a
senha de um administrador.

Dele mesmo não se abre a **tela** nem os **arquivos** (seria a tela mostrando a si mesma).
O **terminal** continua disponível, se o seu acesso permitir. Se ele ainda não estiver
cadastrado, o topo da lista oferece **Cadastrar…**.

## Computadores salvos neste aparelho ("Nesta rede")

Os computadores da rede local ([cenário F](04-cenarios.md#f-sem-servidor-rede-local-ou-tailscale))
ficam só no seu aparelho, não no servidor: não dá para compartilhá-los. Cada pessoa adiciona
os seus. No painel deles há **Editar…** e **Remover…**.
