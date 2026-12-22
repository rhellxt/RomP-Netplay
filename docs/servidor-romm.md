# Servidor RomM

O Netplay precisa de um RomM 5.5 ou mais novo, acessível por todos os jogadores. O RomM 5.5.x
original só aceita o cookie do navegador em `/netplay/socket.io`; o RomP usa um Client Token
(`rmm_...`). Há duas saídas.

## Opção 1: romm-arena

[`romm-arena`](https://github.com/rhellxt/romm-arena) é um fork do RomM com suporte nativo ao token,
lobby global, player no navegador e TURN.

## Opção 2: aplicar o patch no RomM 5.5.x

Troque `romm` pelo nome do seu contêiner:

```bash
docker exec -i romm python3 - < scripts/patch_romm_netplay_token.py
docker restart romm
```

O patch acrescenta:

- autenticação por Client Token no Socket.IO do Netplay;
- `GET /api/netplay/rooms`, com todas as salas abertas;
- botão **Netplay** no menu do RomM, com lobby e player no navegador, sem baixar a ROM.

| Opção | Efeito |
|---|---|
| `--token-only` | Só a autenticação, sem lobby web |
| `--revert` | Restaura os arquivos originais |
| `--target`, `--api-target`, `--web-root` | Caminhos, se a sua instalação for diferente |

Para reverter:

```bash
docker exec -i romm python3 - --revert < scripts/patch_romm_netplay_token.py
docker restart romm
```

O patch pode ser repetido sem efeito colateral. Rode-o de novo depois de atualizar o RomM, recriar
o contêiner ou atualizar o RomP Netplay.

## Rede

- Proxy reverso: `/netplay/socket.io/` precisa aceitar WebSocket. Em nginx:

  ```nginx
  proxy_http_version 1.1;
  proxy_set_header Upgrade $http_upgrade;
  proxy_set_header Connection "upgrade";
  ```

- Use HTTPS. Fora de `localhost`, o navegador só libera o microfone em página segura.
- O RomP lê os servidores STUN/TURN de `EJS_NETPLAY_ICE_SERVERS` em `GET /api/config`. Sem essa
  configuração, usa o STUN do Google, que não atende redes com NAT simétrico ou CGNAT nos dois lados;
  nesses casos configure um servidor TURN no RomM.
