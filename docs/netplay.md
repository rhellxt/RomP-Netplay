# Netplay

Implementado em `crates/romp-netplay`, compatível com o RomM 5.5.x e com o `netplay.js` do
EmulatorJS.

## Módulos

| Arquivo | Papel |
|---|---|
| `rest.rs` | API REST e autenticação (`NetplayAuth`) |
| `socketio.rs`, `signaling.rs` | Socket.IO 5 sobre WebSocket; salas e troca de sinais |
| `protocol.rs` | Tipos exatamente como trafegam na rede |
| `host.rs`, `guest.rs` | Motores de cada lado |
| `media.rs` | H.264 (GPU por `ffmpeg` ou OpenH264) e Opus |
| `input.rs` | Tradução dos controles |

No app: `play.rs` (Host), `netplay_guest.rs` (Guest), `app/game.rs` (lobby), `voice.rs`
(microfone e voz), `ffmpeg_install.rs` (FFmpeg no Windows).

## Conexão

```mermaid
sequenceDiagram
  participant H as Host
  participant R as RomM
  participant G as Guest
  H->>R: open-room
  G->>R: GET /api/netplay/list
  G->>R: join-room
  R-->>H: users-updated
  H->>R: webrtc-signal (offer)
  R-->>G: offer
  G->>R: webrtc-signal (answer)
  R-->>H: answer
  Note over H,G: candidatos ICE nos dois sentidos
  H->>G: vídeo, áudio, voz
  G->>H: controles, voz
```

- Endpoint: `/netplay/socket.io/?EIO=4&transport=websocket`, no namespace raiz.
- O token do RomM vai em `Authorization: Bearer` e no `auth.token` do Socket.IO. O RomM original
  ignora esse token; por isso o patch ([servidor-romm.md](servidor-romm.md)).
- O Host sempre faz a oferta. O Guest pede renegociação se ela não chegar em 2,5 s.
- O lobby global do RomP descobre salas pelos jogos listados em `GET /api/activity`; a página de um
  jogo consulta só as salas dele.
- Salas de 2 a 4 jogadores. O Host é P1; os demais seguem a ordem das chaves em `users-updated`.
- Tempos limite: 15 s para conectar e para cada confirmação do RomM.

## Mídia

| Qualidade | Taxa | FPS máx. | Resolução máx. |
|---|---|---|---|
| Low | 1 Mbps | 30 | 960×540 |
| Balanced (padrão) | 2 Mbps | 60 | 1280×720 |
| High | 4 Mbps | 60 | 1280×720 |

- Ordem de tentativa na GPU: Linux NVENC, VA-API, QSV; Windows NVENC, AMF, QSV, MediaFoundation;
  macOS VideoToolbox. Cada uma é testada com um quadro real; nenhuma serviu, usa OpenH264.
- O `ffmpeg` é procurado nesta ordem: o baixado pelo RomP, ao lado do executável, no `PATH`.
- VA-API usa sempre `/dev/dri/renderD128`.
- Imagens próximas de 4:3 são ajustadas para 4:3 exato, porque o EmulatorJS corta as mais estreitas.
- Só o quadro mais recente é codificado; nada espera pela rede. Um novo Guest ou um pedido PLI/FIR
  marca o próximo quadro como quadro-chave. Isso vale para o OpenH264; o pipe do `ffmpeg` não
  recebe o pedido e gera um quadro-chave a cada 30 quadros.
- Áudio do jogo: Opus, 48 kHz estéreo, pacotes de 20 ms.

## DataChannels

**`inputs`** (ordenado, JSON):

| Mensagem | Sentido | Uso |
|---|---|---|
| `{"player":1,"index":8,"value":1}` | Guest → Host | Botão ou direcional analógico |
| `{"type":"host-info","encoder":"…","hw":true}` | Host → Guest | Encoder em uso |
| `{"type":"voice-speaking","slot":1,"player_name":"…"}` | Host → Guest | Quem está falando |
| `{"type":"host-left"}` | Host → Guest | Host encerrou |

Índices 0–15 são os botões libretro (B, Y, Select, Start, ↑, ↓, ←, →, A, X, L, R, L2, R2, L3, R3);
16–23 são as direções dos analógicos, com valor de 0 a 32767; 24–29 são atalhos do EmulatorJS e são
ignorados. O Host troca o campo `player` pela porta atribuída ao Guest.

**`voice`** (sem ordem, sem retransmissão): primeiro byte é o slot do jogador, o restante é um
pacote Opus mono de 20 ms. O navegador usa uma trilha de áudio WebRTC no lugar deste canal. O Host
repassa a voz de cada Guest aos demais.

O chat vai pelo RomM (`data-message`), não pelo WebRTC.

## Falhas e fallbacks

| Falha | O que acontece |
|---|---|
| Encoder da GPU não inicia ou cai | `warn!`, troca para OpenH264 e atualiza o HUD |
| RomM sem servidores ICE | Usa o STUN público do Google |
| Um Guest não conecta | Registrado; a sala continua. Os botões presos são soltos |
| Saída de som indisponível no Guest | Continua mudo |
| Microfone indisponível | Registrado; o restante continua |
| Conexão com o RomM cai | A sessão de Netplay termina; no Host o jogo continua |
| Host sai | O Guest vê a tela de encerramento e **Leave Room** |

Não há reconexão automática à sala depois que a conexão com o RomM cai.

## Testar só a sinalização

```bash
export ROMM_URL=https://romm.exemplo ROMM_TOKEN=rmm_...
cargo run -p romp-netplay --example probe -- list <game_id>
cargo run -p romp-netplay --example probe -- host <game_id> <sala> <jogador> [senha]
cargo run -p romp-netplay --example probe -- join <game_id> <session_id> <jogador> [senha]
```
