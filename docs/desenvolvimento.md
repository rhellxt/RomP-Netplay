# Desenvolvimento

Prepare o ambiente com `scripts/instalar-ambiente.sh --dev` ([instalacao.md](instalacao.md)).

## Ciclo de trabalho

```bash
cargo run -p romp-app                                   # exige romp-runner compilado: cargo build
ROMP_NETPLAY_DISABLE_HW=1 cargo test -p romp-netplay --locked
LC_ALL=C ROMP_NETPLAY_DISABLE_HW=1 make check           # igual ao CI
```

`make check` reúne `file-sizes` (limite de 5 MiB por arquivo), `fmt-check`, `clippy`, `test`, `deny`,
`typos`, `workflows` e `translations-check`. Rode partes isoladas durante o trabalho e o conjunto
antes do push de mudanças grandes.

Sem RomM: `target/release/romp --core <core> --rom <arquivo>` abre um jogo direto. Com
`--smoke <pasta>`, joga por instantes, salva um quadro e sai com erro se falhar.

Para ver o Netplay inteiro em uma só máquina, abra duas instâncias com pastas de dados separadas:

```bash
ROMP_DATA_DIR=/tmp/romp-host  target/release/romp &
ROMP_DATA_DIR=/tmp/romp-guest target/release/romp &
```

## Variáveis de ambiente

| Variável | Efeito |
|---|---|
| `RUST_LOG` | Nível de log (`info` por padrão). Ex.: `romp_netplay=debug,info` |
| `ROMP_DATA_DIR` | Pasta de dados |
| `ROMP_LANGUAGE` | Idioma da interface |
| `ROMP_PLATFORM` | Aparência do console com `--core`/`--rom` (ex.: `snes`) |
| `ROMP_NETPLAY_DISABLE_HW` | Força a codificação na CPU |
| `ROMP_SYNC_READBACK` | Leitura síncrona dos quadros Vulkan |
| `ROMP_VULKAN_LIBRARY` | Caminho da biblioteca Vulkan |
| `ROMP_NO_SANDBOX` | Desliga o sandbox. Só para diagnóstico |
| `ROMP_SANDBOX_PERMISSIVE_READ` | Libera leitura em qualquer pasta. Só para diagnóstico |
| `ROMP_SANDBOX_PERMISSIVE_MACH` | macOS: libera serviços Mach. Só para diagnóstico |
| `ROMP_PRETEND_VERSION`, `ROMP_RTL` | Só em builds de debug: finge outra versão (ex.: `0.25.0-netplay.1`); interface da direita para a esquerda |

As variáveis `ROMP_NO_SANDBOX`, `ROMP_SANDBOX_*` e afins valem se tiverem qualquer valor, até `0`.

## Traduções

Textos em `@tr(...)` (Slint) e `tr!(...)` (Rust). Depois de mudar algum, rode
`LC_ALL=C make translations` e inclua `crates/romp-app/translations/*.pot`. Os `.po` vêm do Crowdin
do upstream; não os edite aqui.

## Tratamento de erros e logs

As regras estão no [GEMINI.md](../GEMINI.md#robustez-o-processo-não-pode-abortar). O código herdado
ainda tem `expect()` em travas (`Mutex::lock`); não copie esse padrão em código novo.

## Trazer mudanças do upstream

```bash
git remote add upstream https://github.com/RompEmu/RomP.git   # uma vez
git fetch upstream
git switch -c atualiza-upstream && git merge upstream/main
```

Confira com atenção `updates.rs`, `play.rs`, `game.slint`, `session.rs`, `Makefile` e `release.yml`, que têm
alterações deste fork, e mantenha `NETPLAY_VERSION`.
