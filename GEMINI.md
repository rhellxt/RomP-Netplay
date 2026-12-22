# RomP Netplay: guia do projeto para modelos de IA

Arquivo principal de instruções. Contém só o essencial; os detalhes ficam em `docs/*.md` e devem
ser lidos **apenas quando a tarefa pedir** (veja o [índice](#índice-da-documentação)).

## O que é

Aplicativo desktop em Rust (Linux e Windows; o código também compila no macOS) que joga a
biblioteca de um servidor [RomM](https://romm.app). É um fork do
[RomP](https://github.com/RompEmu/RomP) que acrescenta **Netplay por streaming WebRTC**: o Host
roda o jogo e transmite vídeo H.264 e áudio Opus; os Guests, em outro RomP ou no navegador, só
assistem e enviam os controles. Não há lockstep nem rollback.

- Repositório: `rhellxt/RomP-Netplay`, branch principal `main`. Upstream: `RompEmu/RomP`.
- Versão: `version` em `Cargo.toml` + `NETPLAY_VERSION` em `crates/romp-netplay/src/lib.rs`
  (ex.: `0.25.0-netplay.23`).
- Estado: protótipo ativo. Licença GPL-3.0-or-later.

## Comandos

| Objetivo | Comando |
|---|---|
| Instalar todo o ambiente (Ubuntu/Debian) | `scripts/instalar-ambiente.sh` (`--dev` inclui as ferramentas de checagem) |
| Conferir o ambiente sem instalar | `scripts/instalar-ambiente.sh --verificar` |
| Compilar e abrir | `scripts/compilar.sh --executar` |
| Compilar e gerar pacotes em `dist/` | `scripts/compilar.sh` |
| Publicar release pelo CI (recomendado) | `scripts/criar-release.sh --ci` |
| Publicar release com `dist/` local | `scripts/criar-release.sh` |
| Ensaiar uma release | `scripts/criar-release.sh --simular` |
| Testes do Netplay | `ROMP_NETPLAY_DISABLE_HW=1 cargo test -p romp-netplay --locked` |
| Checagem rápida | `cargo fmt --all --check && cargo clippy -p <crate> --all-targets --locked -- -D warnings` |
| Tudo o que o CI confere | `LC_ALL=C ROMP_NETPLAY_DISABLE_HW=1 make check` |

`ROMP_NETPLAY_DISABLE_HW=1` é necessário nos testes em máquinas com GPU: dois testes de H.264
esperam o primeiro quadro na hora, e o encoder por GPU o entrega com atraso. `LC_ALL=C` mantém a
ordem dos templates de tradução igual à do CI.

## Mapa do código

| Caminho | Papel |
|---|---|
| `crates/romp-app` | Interface (Slint, em `ui/`), RomM, biblioteca, saves, atualização, telas de Netplay |
| `crates/romp-runner` | Processo filho isolado que carrega o emulador (core libretro) |
| `crates/romp-proto` | Mensagens e memória compartilhada (quadros e áudio) entre app e runner |
| `crates/romp-netplay` | Sinalização Socket.IO, WebRTC, codificação, controles remotos, voz |
| `crates/romp-libretro`, `crates/romp-cheevos` | API libretro; RetroAchievements (rcheevos embutido) |
| `scripts/` | Ambiente, compilação, release e o patch do servidor RomM |
| `packaging/`, `Makefile`, `.github/workflows/` | Pacotes, alvos de build e CI |

Pontos de entrada do Netplay: `crates/romp-app/src/play.rs` (Host dentro do jogo),
`crates/romp-app/src/netplay_guest.rs` (Guest), `crates/romp-app/src/app/game.rs` (lobby),
`crates/romp-netplay/src/{host,guest,media,signaling}.rs`.

## Invariantes

1. O formato das mensagens de rede é o do RomM 5.5.x e do EmulatorJS. Mudá-lo quebra o jogo com o
   navegador; veja `docs/netplay.md` antes de tocar em `protocol.rs`, `input.rs` ou `socketio.rs`.
2. Rede, WebRTC e codificação ficam no `romp-app`; nada disso entra no `romp-runner`.
3. A codificação nunca bloqueia a emulação: só o quadro mais recente é mantido.
4. O índice do jogador vem da ordem das chaves de `users-updated`; não ordene o roster.
5. O player web fica dentro de `scripts/patch_romm_netplay_token.py`. Mudança no protocolo de
   DataChannel, voz ou chat precisa ser feita também lá.
6. Texto de interface usa `@tr`/`tr!`. Ao mudar algum, rode `LC_ALL=C make translations` e inclua
   os `.pot` no commit.
7. O atualizador só pode consultar `rhellxt/RomP-Netplay` e só aceita versões `X.Y.Z-netplay.N`. Ao
   trazer código do upstream, não deixe `updates.rs` nem `APPIMAGE_UPDATE` (`Makefile`) voltarem a
   apontar para `RompEmu/RomP`: os usuários perderiam o Netplay.

## Regras de trabalho

### Commits, push e documentação (automático)

A cada modificação de código, sem perguntar:

1. Rode as checagens proporcionais à mudança (tabela acima).
2. Atualize na mesma leva a documentação afetada: `docs/*.md`, este arquivo, `README.md` e, se o
   usuário final notar a mudança, a seção `[Unreleased]` do `CHANGELOG.md`.
3. Faça **commits pequenos**, um assunto por commit, título no imperativo dizendo o que muda.
   Adicione os arquivos pelo nome; não use `git add -A`.
4. Faça `git pull --rebase` e `git push`.
5. Confira o CI do commit (`gh run list`) e corrija o que a mudança tiver quebrado.

Não acrescente coautoria nem crédito a ferramenta ou modelo de IA nos commits (`CONTRIBUTING.md`).

### Branches e pull requests (automático)

- Mudança pequena vai direto na `main`. Use branch para trabalho longo, arriscado ou quando pedido.
- O modelo abre o PR, revisa o próprio diff, acompanha o CI, corrige falhas e faz o merge com
  `gh pr merge --squash --delete-branch` quando o CI estiver verde, sem consultar o desenvolvedor.
  Isto substitui, neste fork, a regra do `CONTRIBUTING.md` herdada do upstream sobre agentes
  abrirem PRs. PRs para `RompEmu/RomP` continuam seguindo a regra de lá.
- O GitHub não deixa o autor aprovar o próprio PR. Se a proteção do branch exigir aprovação de
  outra pessoa, avise; não contorne a proteção.

### Conflitos

Resolva sozinho, preservando a intenção dos dois lados, e rode os testes depois. Em `Cargo.lock`
e `.pot`, gere o arquivo de novo em vez de editar as marcas de conflito.

### Quando perguntar

Pergunte ao desenvolvedor, por prompt, com opções e uma recomendação, só quando houver uma decisão
real: comportamento do produto, quebra de compatibilidade, perda de dados, conflito em que os dois
lados não podem coexistir, ou publicação de uma release não pedida. Detalhe técnico com solução
convencional não é motivo para perguntar.

### Limites

- Nunca faça `push --force` na `main`, não mova tags publicadas e não descarte trabalho alheio.
- Nunca coloque tokens (`rmm_...`), senhas, chaves ou endereços privados em commits ou logs.

### Robustez: o processo não pode abortar

- Código de produção novo não usa `unwrap()`, `expect()`, `panic!` nem indexação sem checagem em
  dados externos. Devolva `Result` e trate no ponto em que há o que fazer.
- Toda operação que pode falhar (rede, GPU, áudio, disco, processo externo) precisa de um
  **fallback** ou de um erro tratado que mantenha o app aberto. Modelos a seguir: GPU → OpenH264
  em `media.rs`; servidores ICE do RomM → STUN público em `host.rs`; som indisponível → Guest mudo
  em `netplay_guest.rs`.
- Falha de um Guest não derruba a sala; falha do Netplay não derruba o jogo.
- Defina timeout para toda espera de rede.
- Fallback não esconde erro: registre-o e, se o usuário perceber o efeito, mostre na interface.
- Nos scripts, etapa opcional avisa e continua; etapa obrigatória para com mensagem clara. Uma
  compilação que falhou nunca é publicada.

### Logs

- Use `tracing` (`error!`, `warn!`, `info!`, `debug!`), nunca `println!`.
- `error!`: a função pedida não aconteceu. `warn!`: houve fallback ou degradação. `info!`: mudança
  de estado (sala aberta, peer conectado, encoder escolhido). `debug!`: repetitivo, por pacote.
- Inclua contexto em campos (`peer_sid`, `room`, `error = %err`). Nada de log por quadro em `info`.
- Scripts gravam em `logs/` (ignorado pelo git) por meio de `scripts/lib/comum.sh`.

## Manutenção desta documentação

- Este arquivo **não pode passar de 40.000 caracteres** (`wc -m GEMINI.md`). Ao crescer, mova o
  detalhe para `docs/` e deixe aqui uma linha e o link.
- Todo documento novo em `docs/` entra no índice abaixo.
- Documentação em português; código, comentários e mensagens de log em inglês, como já são.
- Documente o que o código faz, conferindo no código, e não o que se pretende.

## Índice da documentação

| Documento | Leia quando for |
|---|---|
| [docs/instalacao.md](docs/instalacao.md) | instalar o ambiente ou o app, em qualquer sistema |
| [docs/arquitetura.md](docs/arquitetura.md) | entender processos, IPC, sandbox, dados em disco |
| [docs/netplay.md](docs/netplay.md) | mexer em sinalização, WebRTC, codificação, voz ou controles |
| [docs/servidor-romm.md](docs/servidor-romm.md) | preparar o RomM, o patch, TURN ou o lobby web |
| [docs/desenvolvimento.md](docs/desenvolvimento.md) | testar, traduzir, usar variáveis de ambiente |
| [docs/compilacao-e-release.md](docs/compilacao-e-release.md) | compilar pacotes, versionar, publicar, entender o CI |
| [docs/troubleshooting.md](docs/troubleshooting.md) | diagnosticar um problema; problemas conhecidos |
| [CHANGELOG.md](CHANGELOG.md), [PRIVACY.md](PRIVACY.md), [CONTRIBUTING.md](CONTRIBUTING.md) | histórico, privacidade, contribuição (em inglês) |
