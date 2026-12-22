# Arquitetura

## Visão geral

```mermaid
flowchart LR
  subgraph Host["Computador do Host"]
    App["romp-app<br/>interface, rede, WebRTC"]
    Runner["romp-runner<br/>emulador isolado"]
    App -- "comandos e controles (socket Unix)" --> Runner
    Runner -- "eventos (socket Unix)" --> App
    Runner -- "quadros e áudio (memória compartilhada)" --> App
  end
  RomM["Servidor RomM<br/>API REST e /netplay/socket.io"]
  Guest["Guest<br/>RomP ou navegador"]
  App -- "sala, SDP, ICE, chat" --- RomM
  Guest -- "sala, SDP, ICE, chat" --- RomM
  App -- "WebRTC: vídeo, áudio, voz" --> Guest
  Guest -- "WebRTC: controles, voz" --> App
```

O RomM só apresenta os participantes e repassa o chat. Vídeo, áudio, voz e controles vão direto
entre Host e Guest, ou por um servidor TURN quando a rede não permite conexão direta.

## Crates

| Crate | Responsabilidade | Arquivos centrais |
|---|---|---|
| `romp-app` | Janela, biblioteca, RomM, saves, downloads, atualização, telas de Netplay | `app.rs`, `play.rs`, `session.rs`, `romm/client.rs`, `store.rs`, `ui/*.slint` |
| `romp-runner` | Carrega o core libretro, desenha (OpenGL/Vulkan), envia quadros e som | `main.rs`, `sandbox*.rs`, `hw_gl.rs`, `hw_vulkan.rs` |
| `romp-proto` | `AppMsg`, `RunnerMsg`, `PadState`, memória compartilhada | `msg.rs`, `frame.rs`, `audio.rs` |
| `romp-netplay` | Tudo do Netplay que independe da interface | veja [netplay.md](netplay.md) |
| `romp-libretro` | Ligação com a API libretro e seu VFS | `lib.rs`, `vfs.rs` |
| `romp-cheevos` | RetroAchievements por meio do rcheevos embutido | `lib.rs` |

## Um jogo, do início ao fim

1. `session.rs` inicia o `romp-runner` com core, ROM, pastas, socket e nomes das memórias
   compartilhadas.
2. O runner conecta ao socket, abre as memórias, aplica o sandbox e carrega o core.
3. O app envia `AppMsg` (controles, pausa, volume, estados salvos) e recebe `RunnerMsg`
   (iniciado, progresso, conquistas, encerrado).
4. O áudio para o Netplay passa por um anel sem travas (`romp-proto/src/audio.rs`, 65.536 amostras,
   cerca de 0,7 s). Sem Netplay ativo, a escrita retorna na primeira checagem.
5. Se o emulador cair, só o runner morre. O app mostra o erro e as últimas linhas do log.

## Sandbox do emulador

O `romp-runner` se restringe antes de carregar o core. O alcance muda por sistema:

| Sistema | Mecanismo | Arquivos | Rede |
|---|---|---|---|
| macOS | `sandbox_init` com `deny default` | restritos | bloqueada (só o socket do app) |
| Linux | Landlock ABI 2 | restritos | **não** bloqueada |
| Windows | Integridade baixa + Job Object | escrita restrita | **não** bloqueada |

No Linux, se o kernel não tiver Landlock, o runner segue sem sandbox e registra um aviso. Em todos
os sistemas o código de rede do Netplay fica no `romp-app`; pedidos do RetroAchievements feitos no
runner são executados pelo app.

## Dados em disco

Pasta base: `~/.local/share/Romp` (Linux), `%LOCALAPPDATA%\Romp` (Windows),
`~/Library/Application Support/Romp` (macOS). `ROMP_DATA_DIR` a substitui.

| Caminho | Conteúdo |
|---|---|
| `romp.db` | Biblioteca e preferências (SQLite) |
| `logs/` | `romp.log` e as quatro execuções anteriores |
| `cores/`, `system/` | Emuladores baixados; BIOS e arquivos de sistema |
| `roms/`, `saves/`, `covers/`, `unpacked/` | Jogos, saves, capas, discos descompactados |
| `tools/` | FFmpeg baixado pelo RomP (Windows) |

Os tokens do RomM e do RetroAchievements ficam no chaveiro do sistema, com um arquivo como
alternativa quando o chaveiro não está disponível (`credentials.rs`).
