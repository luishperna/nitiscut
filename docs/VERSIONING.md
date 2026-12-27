# Versionamento Semântico & Fluxo de Release — NitisCut

O **NitisCut** segue o padrão **Semantic Versioning 2.0.0 (`MAJOR.MINOR.PATCH`)**, compatível com o auto-updater embutido (`semver::Version`) e com o pipeline automático de releases no GitHub Actions (`.github/workflows/release.yml`).

---

## 1. Quando incrementar cada número (`X.Y.Z`)

| Parte | Exemplo | Quando incrementar |
| :--- | :--- | :--- |
| **`PATCH` (`Z`)** | `0.2.0` → `0.2.1` | Correções de bugs (`fix`), melhorias de performance (`perf`) ou ajustes pequenos de UI sem adicionar funcionalidades novas. |
| **`MINOR` (`Y`)** | `0.2.0` → `0.3.0` | Novas funcionalidades (`feat`) compatíveis com projetos existentes (ex.: novos modos, ferramentas na timeline, opções de exportação). |
| **`MAJOR` (`X`)** | `0.x.y` → `1.0.0` | Primeira versão estável pública (`1.0.0`) ou, a partir da `1.0.0`, mudanças incompatíveis com versões anteriores. |

> **Regra do Auto-Updater:** o atualizador compara versões estritamente via SemVer (`remoto > atual`) e bloqueia downgrades.
> Por exemplo: `0.1.0-alpha < 0.1.0 < 0.2.0 < 0.2.1 < 1.0.0`.

---

## 2. Fonte Única da Verdade

A versão oficial do projeto fica em `Cargo.toml` (`[workspace.package] version = "X.Y.Z"`):
- Todas as crates internas herdam `version.workspace = true`.
- O binário embute a versão em tempo de compilação (`CARGO_PKG_VERSION`).
- O script de empacotamento (`packaging/windows/build-windows.ps1`) e o workflow de release (`.github/workflows/release.yml`) leem diretamente do `Cargo.toml`.
- Os valores padrão em `ui/app.slint` e `packaging/windows/nitis-cut.iss` são mantidos sincronizados automaticamente pelo script de bump.

---

## 3. Como criar uma nova versão (Sem precisar decorar nada)

Use o script `scripts/bump-version.ps1` na raiz do repositório:

```powershell
# Subir PATCH (ex.: 0.2.0 -> 0.2.1)
.\scripts\bump-version.ps1 patch

# Subir MINOR (ex.: 0.2.0 -> 0.3.0)
.\scripts\bump-version.ps1 minor

# Subir MAJOR (ex.: 0.2.0 -> 1.0.0)
.\scripts\bump-version.ps1 major

# Ou definir uma versão exata:
.\scripts\bump-version.ps1 0.2.0
```

O script faz automaticamente:
1. Lê a versão atual no `Cargo.toml` e calcula a próxima versão SemVer.
2. Atualiza `Cargo.toml`, `ui/app.slint` e `packaging/windows/nitis-cut.iss`.
3. Atualiza o `Cargo.lock` (`cargo check --workspace --quiet`).
4. Mostra exatamente os comandos finais para publicar a release.

---

## 4. Publicando a Tag e Disparando o GitHub Release

Depois de rodar o `bump-version.ps1` e revisar `git diff`:

```powershell
git add Cargo.toml Cargo.lock ui/app.slint packaging/windows/nitis-cut.iss
git commit -m "chore(release): bump version to v0.2.0"
git tag -a v0.2.0 -m "Release v0.2.0"
git push origin main --follow-tags
```

### O que acontece automaticamente no GitHub Actions (`.github/workflows/release.yml`)
Ao receber uma tag `vX.Y.Z`:
1. Valida que a tag `vX.Y.Z` bate exatamente com o `Cargo.toml`.
2. Extrai as notas da versão a partir do `CHANGELOG.md` (ou gera automaticamente a partir dos *Conventional Commits* entre a tag anterior e a nova, se a seção ainda não estiver preenchida).
3. Baixa o FFmpeg x64, compila o binário em release e gera o instalador Windows (Inno Setup).
4. Gera e assina criptograficamente (Ed25519 + SHA-256) o manifesto `latest.json` (já com o resumo real das novidades) e `latest.json.sig`.
5. Publica a **GitHub Release** com as notas formatadas e atualiza o link fixo `NitisCut-Windows-Setup.exe`.
6. Todos os usuários em versões anteriores passam a receber o aviso de atualização automaticamente em **Configurações → Sobre**.

> **Sincronizar descrições antigas:** caso edite textos antigos no `CHANGELOG.md`, basta rodar manualmente o workflow **Sync GitHub Release Notes** (`.github/workflows/sync-release-notes.yml`) na aba Actions do GitHub — ele atualiza apenas o texto das releases publicadas, sem tocar em instaladores, tags ou assinaturas Ed25519.
