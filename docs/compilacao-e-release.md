# Compilação e release

## Compilar

```bash
scripts/compilar.sh                 # tudo, em dist/
scripts/compilar.sh --so-binarios   # target/release/romp e romp-runner
scripts/compilar.sh --appimage      # binários + AppImage
scripts/compilar.sh --executar      # binários, e abre o app
```

O script usa o `Makefile`, grava `logs/compilar-*.log` e sai com `0` (certo), `1` (não compilou) ou
`2` (compilou, mas algum pacote falhou; os outros foram gerados). Uma compilação completa registra
versão, commit e glibc em `dist/COMPILACAO.txt`, que o script de release confere.

Compilar em um sistema mais novo que o Ubuntu 22.04 costuma gerar binários que não abrem em sistemas
antigos. O script detecta e avisa. Servem para uso local; para publicar, prefira o CI.

**Windows:** em GitHub → Actions → **Build** → *Run workflow*. O `.zip` fica nos artefatos.

## Versão

`<version de Cargo.toml>-<NETPLAY_VERSION>`; a tag é essa versão com `v` na frente.

1. Aumente `NETPLAY_VERSION` em `crates/romp-netplay/src/lib.rs`. `Cargo.toml` só muda ao incorporar
   uma versão nova do upstream.
2. No `CHANGELOG.md`, crie a seção `## [0.25.0-netplay.N] - AAAA-MM-DD`; ela vira as notas da release.
3. Atualize o selo de versão no `README.md`.
4. Commit, push e CI verde na `main`.

## Publicar

```bash
scripts/criar-release.sh --ci --simular   # confere, sem alterar nada
scripts/criar-release.sh --ci             # recomendado
```

| | `--ci` | sem opção |
|---|---|---|
| Quem compila | GitHub Actions, no Ubuntu 22.04 e no Windows | sua máquina (`dist/`) |
| Teste de cada pacote antes de publicar | sim | não |
| Precisa de `gh` autenticado | não | sim (`gh auth login`) |

Antes de publicar, o script exige: nenhum arquivo sem commit, commit em `origin/main`, seção no
CHANGELOG e tag livre ou no mesmo commit. No modo local, também: pacotes desse commit, somas válidas
e compatibilidade com o Ubuntu 22.04 (`--permitir-glibc-nova` dispensa a última). Ele pede
confirmação; `--sim` a dispensa.

No modo local, criar a release cria a tag e isso também dispara o workflow **Release**. Ele encontra
a release pronta, substitui os pacotes Linux pelos do CI e acrescenta o do Windows. Se o upload local
cair no meio, rode o script de novo.

## Atualização automática

O app consulta uma vez por dia as releases de `rhellxt/RomP-Netplay` (`updates.rs`), inclusive as
pré-releases, e oferece a de maior versão. Para uma release ser encontrada:

- a tag precisa ser `vX.Y.Z-netplay.N`; qualquer outra, como `nightly` ou `v0.26.0`, é ignorada;
- os pacotes precisam manter os nomes gerados pelo `Makefile` com `VERSION` igual à tag. Sem o pacote
  do sistema do usuário, o app só abre a página da release.

O AppImage usa o mesmo repositório para o AppImageUpdate (`APPIMAGE_UPDATE` no `Makefile`).

## Workflows

| Workflow | Quando roda | O que faz |
|---|---|---|
| CI | push na `main`, PR | Formatação, clippy, testes (Linux, Windows, macOS), dependências, ortografia |
| Release | tag `v*` | Compila, testa cada pacote e publica como pré-release |
| Build | manual | Só compila; artefatos na página da execução |
| Nightly | manual | Substitui a pré-release `nightly` |
| Test the AppImage | PR que mexe em empacotamento | Compila e testa o AppImage |
| Translations | mudança nos `.pot`, diário | Sincroniza com o Crowdin; exige os segredos `CROWDIN_*` |

As versões das actions são travadas em `.github/workflows/actions.lock`. Ao trocar uma, atualize com
`gh actions-lock`.

## Release que falhou

A publicação exige que **todos** os jobs passem, inclusive o do macOS. Se um falhou por motivo
passageiro, use *Re-run failed jobs* na página da execução (ou `gh run rerun <id> --failed`). Se a
correção exigir mudança no código, aumente `NETPLAY_VERSION`; não mova a tag.
