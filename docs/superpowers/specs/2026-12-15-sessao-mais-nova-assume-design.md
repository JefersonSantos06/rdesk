# A sessão mais nova assume, com aviso (desenho curto)

Data: 2026-12-15. Pré-requisito de
[teclado e mouse compartilhados](2026-12-15-teclado-mouse-compartilhado-design.md).

**Intenção.** Hoje um computador com alguém conectado recusa outra pessoa como "em uso". O
dono acha isso ruim: prefere que quem chega assuma e que quem estava saiba quem assumiu.

**Como é hoje** (`crates/host/src/server.rs`, a vaga `current`): a sessão nova da mesma
pessoa substitui a antiga (`close::REPLACED`); a de outra pessoa é recusada (`close::BUSY`);
um agente de IA nunca tira uma pessoa, e a pessoa assume no lugar do agente.

**Como fica.**
- Host: uma sessão nova de qualquer pessoa assume e fecha a anterior com `close::REPLACED`;
  o motivo leva quem assumiu (o mesmo rótulo que o host já usa para quem conecta). O registro
  de eventos do host anota "Fulano assumiu no lugar de Beltrano".
- Continua: o pedido de autorização a quem está no computador vem antes (a nova só derruba
  alguém depois de aprovada); um agente de IA não tira uma pessoa e recebe "em uso"; a pessoa
  assume no lugar do agente.
- Cliente (`crates/core/src/conn.rs`, `session_end`): "Fulano assumiu este computador; esta
  sessão foi fechada." Sem nome no motivo (host antigo), o texto genérico de hoje. Não
  reconecta sozinha (já é assim), então ninguém derruba o outro em loop. Vale para o app, a
  linha de comando e o app do celular (todos usam `rdesk-core`).
- Host antigo: regra antiga.

**Abordagens.** (1) A mais nova assume, com aviso — escolhida: pequena e clara. (2) Duas
pessoas ao mesmo tempo — reforma do host (vaga única, captura por sessão, tela preta, bloqueio
e autorização pensados para uma pessoa); fica como projeto futuro.

**Fora.** Duas pessoas vendo a mesma tela; as sessões do grupo de teclado e mouse (no outro
desenho).
