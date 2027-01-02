<div align="center">

<p>
  <a href="./README.md">🇺🇸 English</a> · <strong>🇧🇷 Português (BR)</strong>
</p>

<br />

<img src="./assets/logo/nitiscut-icon.svg" alt="NitisCut" width="76" height="76" />

<h1>NitisCut</h1>

<p>
  <strong>Gravador inteligente desktop com auto-corte por movimento e editor magnético embutido.</strong>
</p>

<p>
  <a href="https://github.com/luishperna/nitiscut/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/luishperna/nitiscut/ci.yml?branch=main&style=flat-square&label=CI&labelColor=18181b" alt="Status do CI" /></a>
  <a href="https://github.com/luishperna/nitiscut/releases/latest"><img src="https://img.shields.io/github/v/release/luishperna/nitiscut?include_prereleases&style=flat-square&label=Release&labelColor=18181b&color=38bdf8" alt="Última Release" /></a>
  <a href="./Cargo.toml"><img src="https://img.shields.io/badge/Rust-Workspace-f97316?style=flat-square&logo=rust&logoColor=white&labelColor=18181b" alt="Rust Workspace" /></a>
  <a href="https://slint.dev"><img src="https://img.shields.io/badge/UI-Slint%201.9-2379f4?style=flat-square&labelColor=18181b" alt="Slint 1.9" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0--only-10b981?style=flat-square&labelColor=18181b" alt="Licença GPL-3.0-only" /></a>
</p>

<p>
  <a href="https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe"><strong>⬇️ Baixar (Windows)</strong></a> ·
  <a href="https://luishperna.github.io/nitiscut/">Site Oficial</a> ·
  <a href="https://luishperna.github.io/nitiscut/guia.html">Guia de Uso</a> ·
  <a href="#arquitetura">Arquitetura</a> ·
  <a href="#primeiros-passos">Primeiros Passos</a>
</p>

<!--
  MÍDIA HERO (Recomendado: print/GIF 16:9 em 1600x900 ou 1280x720, ou vídeo MP4 nativo do GitHub)
  Opção A — Imagem ou GIF local (salve em assets/preview.png ou assets/demo.gif e descomente):
  <br />
  <img src="./assets/preview.png" alt="Interface do NitisCut" width="100%" />

  Opção B — Player de vídeo nativo do GitHub:
  Arraste um arquivo .mp4 no editor do README no GitHub e cole a URL gerada
  https://github.com/user-attachments/assets/... em uma linha própria abaixo.
-->

</div>

---

## Visão Geral

O **NitisCut** é um gravador desktop nativo com editor de vídeo embutido desenvolvido em **Rust**, pensado para fluxos criativos de bancada — como **pintura de miniaturas em 4K**, artesanato e tutoriais.

Ele grava automaticamente apenas quando há movimento em cena, remove pausas mortas com um clique e exporta arquivos `.mp4` padrão prontos para **YouTube (16:9 4K/1080p)** e **Reels / TikTok / Kwai (9:16 1080×1920)** — com **zero formatos proprietários** e pipelines acelerados por GPU.

> [!TIP]
> **Quer testar agora?** Baixe o instalador completo para Windows x64 (com FFmpeg embutido) na [**Última Release**](https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe) ou consulte o [**Guia de Uso**](https://luishperna.github.io/nitiscut/guia.html).

---

## Principais Recursos

| Recurso | Descrição |
| :--- | :--- |
| **Gravação por Movimento** | Captura até **4K/60fps** (`nokhwa`) com detecção paralela em tempo real (`image` + `rayon`), buffers de pré-roll/pós-roll configuráveis e toggle de microfone ao vivo (`cpal`). |
| **Edição Automática (Auto-Edit)** | Analisa múltiplos takes em paralelo para identificar trechos ativos e eliminar pausas automaticamente. |
| **Timeline Magnética** | Trilha sem lacunas (*auto-ripple*) com filmstrips de 5 frames, reordenação via arraste, corte pelas bordas, alinhamento magnético com guia visual e Undo/Redo completo. |
| **Overlays Interativos & PiP** | Camadas de **Texto**, **Imagem** e **Vídeo PiP** ao vivo empilhadas de baixo para cima, posicionáveis no viewport, além de edição contextual e em lote (`Ctrl+A`). |
| **Áudio, Narração & Importação por URL** | Trilha dedicada de áudio com narração sincronizada (`3..2..1`), arraste de arquivos locais e importação direta de áudio via links do YouTube, SoundCloud e Spotify. |
| **Exportação Híbrida via GPU** | Caminho instantâneo sem perdas (`-c copy`) para cortes simples, `filter_complex` declarativo para composição completa e encoding multi-chunk inteligente (`NVENC` → `QuickSync` → `AMF` → `x264`). |
| **Interface Neutra & Atualizador Seguro** | Paleta em escala de cinza puro calibrada para não distorcer a percepção de cor na bancada, com atualizações no app verificadas por Ed25519 e logs de diagnóstico por sessão. |

---

## Stack Tecnológica

| Camada | Tecnologias |
| :--- | :--- |
| **Linguagem Principal** | Rust (edition 2021, lints rígidos no workspace: `unsafe_code = "deny"`, `unwrap_used = "deny"`) |
| **Interface Desktop** | Slint 1.9 (`no-frame`, renderização acelerada por GPU, tokens neutros em escala de cinza) |
| **Captura de Vídeo & Áudio** | `nokhwa` (Media Foundation / V4L2 / AVFoundation), `cpal`, fan-out limitado com `crossbeam-channel` |
| **Motor de Movimento** | `image` + `rayon` para diff paralelo de pixels em resolução reduzida |
| **Pipeline de Mídia** | `ffmpeg` / `ffprobe` nativos (encoders HW, `-c copy`, `filter_complex`), `yt-dlp` sob demanda |
| **Distribuição & Segurança** | Inno Setup (Windows x64), GitHub Actions CI/CD, auto-updater verificado por Ed25519 (`ed25519-dalek`) + SHA-256 |

---

## Arquitetura

O NitisCut é estruturado como um **Cargo Workspace modular** baseado em **Domain-Driven Design (DDD)** e **Arquitetura Hexagonal (Ports & Adapters)**. As crates `nitiscut-domain` e `nitiscut-editor` não possuem dependências de hardware, UI ou FFmpeg, garantindo testes determinísticos e isolados para toda a lógica da timeline.

```mermaid
flowchart TB
    APP["nitis-cut — Composition Root"]

    subgraph UILayer["Apresentação & Aplicação"]
        UI["nitiscut-ui — UI Slint GPU"]
        EDITOR["nitiscut-editor — Timeline Magnética & Undo/Redo"]
        UI --> EDITOR
    end

    subgraph Adapters["Adaptadores de Hardware & Mídia"]
        CAPTURE["nitiscut-capture — Câmera 4K & Mic Fan-Out"]
        MOTION["nitiscut-motion — Detecção Paralela de Movimento"]
        MEDIAIO["nitiscut-media-io — FFmpeg HW & Voiceover"]
    end

    DOMAIN(["nitiscut-domain — Núcleo DDD Puro & Ports"])

    APP --> UILayer
    APP --> Adapters
    UILayer --> DOMAIN
    Adapters --> DOMAIN
```

### Estrutura do Workspace

```text
nitis-cut/
├── src/                      # Composition Root, runtime de threads, updater e diagnósticos
├── ui/                       # Interface Slint frameless, tokens de tema, telas, componentes e ícones
├── crates/
│   ├── nitiscut-domain/      # Núcleo DDD puro: Entidades, Value Objects, Eventos e Ports
│   ├── nitiscut-capture/     # Câmera até 4K/60fps + toggle de microfone + fan-out zero-copy
│   ├── nitiscut-motion/      # Detector paralelo de movimento + máquina de estados pré/pós-roll
│   ├── nitiscut-media-io/    # Gravador HW FFmpeg, exportador híbrido e narração ao vivo
│   ├── nitiscut-editor/      # Casos de uso da timeline, overlays, edição em lote e Undo/Redo
│   └── nitiscut-ui/          # Adaptador Slint, ViewModels e caches de textura GPU
├── packaging/                # Instalador Windows (Inno Setup) e scripts de empacotamento
└── website/                  # Landing page bilíngue e guia do usuário (GitHub Pages)
```

Para decisões arquiteturais (ADRs), políticas de backpressure e plano de evolução, consulte [ARCHITECTURE.md](./ARCHITECTURE.md), [ROADMAP.md](./ROADMAP.md), [SECURITY.md](./SECURITY.md) e [CONTRIBUTING.md](./CONTRIBUTING.md).

---

## Primeiros Passos

### Para Usuários (Windows)

1. Baixe o instalador [**NitisCut-Windows-Setup.exe**](https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe) (FFmpeg já incluso).
2. Execute o instalador e abra o **NitisCut**.
3. Mantenha o app atualizado por **Configurações → Sobre → Verificar atualizações** (assinatura Ed25519 + SHA-256) ou acesse [todas as releases e checksums](https://github.com/luishperna/nitiscut/releases).

### Para Desenvolvedores

#### Pré-requisitos

- **Rust** stable toolchain (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **FFmpeg** e **FFprobe** disponíveis no `PATH`
- **Ferramentas de build da plataforma:** Visual Studio C++ Build Tools (Windows), `libv4l-dev` + `libasound2-dev` (Linux) ou Xcode CLT (macOS)

#### Executar Localmente

```bash
# 1. Clonar o repositório
git clone https://github.com/luishperna/nitiscut.git
cd nitiscut

# 2. Rodar testes e verificações estáticas
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# 3. Iniciar a aplicação
cargo run
```

<details>
<summary><strong>Comandos adicionais para desenvolvimento</strong></summary>

```bash
# Verificar formatação em todo o workspace
cargo fmt --all -- --check

# Rodar testes de domínio totalmente isolados (sem câmera, microfone, GPU ou FFmpeg)
cargo test -p nitiscut-domain -p nitiscut-editor
```

</details>

---

## Licença

Distribuído sob a licença **GNU General Public License v3.0 (`GPL-3.0-only`)**. Veja [LICENSE](./LICENSE) para mais detalhes.

---

## Autor

<table>
  <tr>
    <td align="center">
      <a href="https://github.com/luishperna">
        <img src="https://avatars.githubusercontent.com/u/96630233?v=4" width="90" alt="Luís Henrique Perna" /><br />
        <sub><strong>Luís Henrique Perna</strong></sub>
      </a><br />
      <sub><a href="https://luishperna.com">Site</a> · <a href="https://linkedin.com/in/luishperna">LinkedIn</a> · <a href="https://github.com/luishperna">GitHub</a></sub>
    </td>
  </tr>
</table>
