# ARCHITECTURE.md — Arquitetura de Software do NitisCut

> **Projeto:** NitisCut (`luishperna/nitis-cut`)
> **Estilo Arquitetural:** Domain-Driven Design (DDD) + Arquitetura Hexagonal (Ports & Adapters) + Pipeline Multimídia Concorrente em Rust.

---

## 1. Visão Geral do Cargo Workspace (`nitiscut-*`)

O projeto é estruturado como um **Cargo Workspace** com 6 crates de biblioteca isoladas por *Bounded Context* e 1 crate binária (`nitis-cut`) que atua exclusivamente como **Composition Root** (injeção de dependências, bootstrap do runtime `tokio` e inicialização da janela Slint).

```mermaid
flowchart TD
    APP["nitis-cut (binário / Composition Root)"]

    UI["nitiscut-ui\n(Slint 1.x + ui/theme.slint)"]
    EDITOR["nitiscut-editor\n(Casos de Uso, Undo/Redo, Lote)"]
    CAPTURE["nitiscut-capture\n(nokhwa + cpal + fan-out)"]
    MOTION["nitiscut-motion\n(image + rayon + pré/pós-roll)"]
    MEDIA["nitiscut-media-io\n(FFmpeg HW/copy/filter_complex + Voiceover)"]
    DOMAIN["nitiscut-domain\n(Entidades, VOs, Eventos, Ports/Traits)"]

    APP --> UI
    APP --> EDITOR
    APP --> CAPTURE
    APP --> MOTION
    APP --> MEDIA
    APP --> DOMAIN

    UI --> EDITOR
    UI --> DOMAIN
    EDITOR --> DOMAIN
    CAPTURE --> DOMAIN
    MOTION --> DOMAIN
    MEDIA --> DOMAIN
```

### Estrutura de Diretórios Planejada

```text
nitis-cut/
├── Cargo.toml                  # Workspace root + dependências centralizadas
├── GEMINI.md                   # Regras rígidas de arquitetura, UX e mentoria
├── ARCHITECTURE.md             # Este documento
├── ROADMAP.md                  # Plano de execução do MVP (Epics & Tasks)
├── CONTRIBUTING.md             # Guia de contribuição open source
├── LICENSE                     # GPL-3.0-only
├── src/
│   └── main.rs                 # Composition Root (binário `nitis-cut`)
├── ui/
│   ├── theme.slint             # Design System oficial (escala de cinza puro)
│   ├── app.slint               # Janela principal frameless (Gravar | Editar)
│   └── components/             # Componentes reutilizáveis (viewport, timeline, inspector)
└── crates/
    ├── nitiscut-domain/        # Núcleo puro (sem I/O, sem UI, sem FFmpeg)
    ├── nitiscut-capture/       # Câmera até 4K/60fps (nokhwa) + microfone (cpal, RF09)
    ├── nitiscut-motion/        # Detector de movimento paralelo (image + rayon)
    ├── nitiscut-media-io/      # Gravação HW, render FFmpeg e voiceover (RF10)
    ├── nitiscut-editor/        # Comandos de edição, seleção, camadas, Undo/Redo
    └── nitiscut-ui/            # Bridge Rust <-> Slint (ViewModels e callbacks)
```

---

## 2. Bounded Contexts & Responsabilidades

### 2.1 `nitiscut-domain` (Core Domain)
Núcleo completamente agnóstico de frameworks e hardware. Contém:
- **Aggregate Root:** `Timeline` — garante as invariantes de continuidade magnética (`RF01`), ordem de camadas (`RF06`–`RF08`) e limites de tempo válidos.
- **Entidades:**
  - `MagneticTrack`: lista ordenada de `VideoClip` sem lacunas temporais (`start_ms` de cada clipe é derivado da soma das durações efetivas dos anteriores).
  - `VideoClip`: referência a um arquivo `.mp4` fonte, `in_ms`, `out_ms`, `speed` (`0.5x`–`4.0x`), `transform` (zoom/escala/pan e enquadramento 16:9 / 9:16), `volume` (`0.0`–`2.0`) e `muted: bool`.
  - `OverlayLayer` e `OverlayItem`: camadas visuais superiores (`TextOverlay`, `ImageOverlay`, `PipVideoOverlay`) com `start_ms`, `duration_ms`, posição/escala e `z_index`.
  - `AudioTrack` e `AudioClip`: trilha dedicada de áudio externo / narração (`RF08`/`RF10`) com `source_path`, `start_ms`, `duration_ms`, `volume` e `muted`.
- **Value Objects:** `TimecodeMs`, `PlaybackSpeed`, `CropFrame`, `AspectRatio` (`Landscape16x9`, `Vertical9x16`), `CaptureProfile` (resolução + FPS dinâmicos, suportando até `4K@60fps`, `4K@30fps`, `1080p@60fps`, `1080p@30fps`), `MotionConfig` (sensibilidade, resolução de análise, `pre_roll_ms`, `post_roll_ms`), `ExportPreset` (YouTube 4K/1080p 30/60fps, Reels/TikTok/Kwai 1080x1920 30/60fps).
- **Eventos de Domínio:** `MotionDetected`, `MotionStopped`, `RecordingStarted`, `RecordingPaused`, `ClipSplit`, `ClipDeleted`, `ExportProgress`, `ExportCompleted`.
- **Ports (Traits):**
  - `VideoSource` / `AudioSource` (captura)
  - `FrameAnalyzer` (análise de movimento e futuros analisadores de IA/gestos)
  - `MediaRecorder` / `MediaExporter` / `VoiceoverRecorder` (mídia I/O)

### 2.2 `nitiscut-capture` (Capture Context)
- Gerencia enumeração de formatos suportados pelo dispositivo e abertura de câmeras nativas em **até 4K/60fps** (incluindo `4K@30fps` e `1080p@60fps`) via `nokhwa` (Media Foundation no Windows, V4L2 no Linux, AVFoundation no macOS).
- Gerencia captura opcional de microfone via `cpal` com toggle em tempo real (`RF09`), enviando silêncio/desacoplamento limpo quando mutado sem derrubar o stream de vídeo.
- Implementa **fan-out zero-copy (`Arc<VideoFrame>`)** usando canais limitados (`crossbeam-channel` / `flume`).

### 2.3 `nitiscut-motion` (Motion Detection Context)
- Recebe frames do fan-out, faz downscale rápido (ex.: `320x180` grayscale) usando `image` e calcula a diferença absoluta de pixels em paralelo com `rayon`.
- Mantém máquina de estados de gravação inteligente:
  - `Standby` (`#f59e0b`) → detecta movimento acima do limiar → descarrega **Ring Buffer de Pré-Roll** (ex.: últimos 2–3s em memória) e transita para `Recording` (`#ef4444`).
  - `Recording` → movimento cessa → aguarda janela de **Pós-Roll** (ex.: 3–5s) → se não houver novo movimento, pausa e retorna para `Standby`.

### 2.4 `nitiscut-media-io` (Media I/O Context)
- **Gravação em disco:** alimenta processo `ffmpeg` via stdin/pipe com encoding acelerado por hardware (detecção automática com fallback: `h264_nvenc` → `h264_qsv` → `h264_amf` → `libx264`), gerando `.mp4` padrão pronto para uso.
- **Exportação Inteligente (2 caminhos):**
  - *Fast Path (`-c copy`):* quando a timeline possui apenas cortes simples sem mudança de velocidade, zoom, aspect ratio, overlays ou mixagem de narração — exportação quase instantânea sem perda de geração.
  - *Compose Path (`filter_complex`):* gera grafo FFmpeg declarativo a partir do `Timeline` do domínio (aplicando `setpts`/`atempo` para velocidade, `scale`/`crop` para zoom e 9:16, encadeamento `overlay` respeitando `RF06`/`RF07`, e `amix` para `RF08`/`RF10`).
- **Narração ao Vivo (`RF10`):** captura PCM do microfone via `cpal` sincronizada com o clock da timeline e salva como clipe de áudio AAC/WAV pronto para a `AudioTrack`.

### 2.5 `nitiscut-editor` (Application / Editor Context)
- Implementa os casos de uso do modo `[ Editar ]` sobre `Timeline`:
  - `SplitClipAtPlayhead` (`RF01`, `RF05`)
  - `DeleteSelectedClips` com fechamento magnético automático (`RF01`)
  - `SelectClip`, `SelectAllClips` (`Ctrl+A`, `RF03`, `RF04`)
  - `ApplyBatchTransform` / `ApplyBatchSpeed` / `ApplyBatchAudio` (`RF03`, `RF04`)
  - `AddOverlay` / `ReorderOverlayLayer` (`RF06`, `RF07`)
  - `AttachAudioClip` / `RecordVoiceoverCommit` (`RF08`, `RF10`)
- Mantém pilha de **Undo / Redo** baseada no padrão *Command* ou *Snapshot* imutável da `Timeline` (leve, pois a `Timeline` armazena apenas metadados e referências aos `.mp4`, nunca bytes de vídeo).

### 2.6 `nitiscut-ui` (Presentation Context)
- Contém a camada Slint (`1.x`) com `no-frame: true`, barra de título customizada, seletor de modo `[ Gravar ] | [ Editar ]`, viewport maximizado e inspetor lateral retrátil em 1 clique (`RF02`).
- Traduz modelos do domínio em `slint::ModelRc` e despacha ações do usuário via canais para o `nitiscut-editor` e para o controlador de captura.

---

## 3. Modelo de Composição de Camadas (`RF01`, `RF06`, `RF07`, `RF08`)

A timeline na interface visual reflete fielmente a hierarquia de renderização de **baixo para cima** para camadas visuais (`RF06`/`RF07`), mantendo a trilha dedicada de áudio na base (`RF08`):

```text
  CAMADAS NA TIMELINE (UI)                  ORDEM DE RENDERIZAÇÃO (Z-ORDER / FFmpeg)
  ┌─────────────────────────────────────┐
  │ [Overlay N] Texto / Imagem / PiP    │  ──► Topo visual (renderizado por último)
  ├─────────────────────────────────────┤
  │ [Overlay 1] Texto / Imagem / PiP    │  ──► Sobre a camada base
  ├─────────────────────────────────────┤
  │ [Base - Magnética] Vídeo Principal  │  ──► Fundo visual (RF06) + Auto-Ripple (RF01)
  │  [Clip A][Clip B][Clip C] (sem gaps)│
  ├═════════════════════════════════════┤
  │ [Áudio / Narração] Trilha Dedicada  │  ──► Mixagem de áudio (amix, RF08 / RF10)
  └─────────────────────────────────────┘
```

### Tradução para `ffmpeg -filter_complex`
1. Cada `VideoClip` da `MagneticTrack` é recortado (`trim` / `atrim`), ajustado em velocidade (`setpts` / `atempo`), escalado/enquadrado (`scale` + `crop` para zoom e 16:9 ou 9:16) e concatenado (`concat=n=K:v=1:a=1`) produzindo `[v_base]` e `[a_base]`.
2. Para cada `OverlayLayer` em ordem crescente (`layer 1 .. layer N`): aplica-se `overlay=x=...:y=...:enable='between(t,start,end)'` encadeado (`[v_base][ov1]overlay[v1]`, `[v1][ov2]overlay[v2]`, etc.), garantindo `RF07`.
3. Se houver clipes na `AudioTrack` (`RF08`/`RF10`), aplica-se `adelay` conforme `start_ms` de cada `AudioClip` e mixa-se com `[a_base]` via `amix`.

---

## 4. Pipeline Paralelo de Captura, Movimento e Gravação

```text
  [Câmera até 4K/60fps (nokhwa)]           [Microfone (cpal, toggle RF09)]
          │                                               │
          │ Arc<VideoFrame>                               │ AudioChunk (PCM)
          ▼                                               │
   ┌──────────────┐                                       │
   │   Fan-Out    │ (crossbeam bounded channels)          │
   └──┬────┬────┬─┘                                       │
      │    │    │                                         │
      │    │    └───────────────────────────┐             │
      │    │                                │             │
      ▼    ▼                                ▼             ▼
  ┌────────┐  ┌──────────────────┐   ┌─────────────────────────┐
  │Preview │  │ nitiscut-motion  │   │   nitiscut-media-io     │
  │(Slint) │  │ (image + rayon)  │   │  Ring Buffer (Pré-Roll) │
  │drop-old│  │ diff paralelo    │──►│  + FFmpeg HW Encoder    │
  └────────┘  │ Standby/Rec/Post │   │  (NVENC/QSV/AMF -> .mp4)│
              └──────────────────┘   └─────────────────────────┘
```

### Política de Backpressure (Crítica para até 4K/60fps — orçamento de ~16.6ms/frame)
- **Canal do Preview (`capacity = 2`):** se a UI estiver ocupada renderizando um frame, o produtor descarta o frame anterior não consumido (`try_send` / drop-oldest). O preview nunca pode travar a captura nem a gravação.
- **Canal do Motion (`capacity = 4`):** análise em resolução reduzida (`320x180`) com `rayon` (opcionalmente com *frame-skip* configurável, ex.: analisar a 15–30Hz mesmo gravando a 60fps) leva `< 2ms`; se saturar momentaneamente, descarta frame intermediário sem impacto na gravação.
- **Canal da Gravação (`capacity = 120` + Ring Buffer de pré-roll):** dimensionado para 2 segundos de folga a 60fps; prioriza integridade dos frames gravados e alerta via evento de domínio se houver pressão de disco/encoder.

---

## 5. Fluxo de Narração Sincronizada (`RF10`)

```text
Usuário clica [ Gravar Voz ] no modo Editar
   │
   ▼
Contagem regressiva na UI: 3 .. 2 .. 1 (sem gravar ainda)
   │
   ▼
Disparo sincronizado em t = playhead_ms:
   ├──► Player reproduz a Timeline em tempo real (visualização no viewport)
   └──► VoiceoverRecorder (cpal) grava áudio do microfone (indicador #ef4444)
   │
   ▼
Usuário clica [ Parar ] (ou timeline chega ao fim)
   │
   ▼
Arquivo de áudio salvo -> AudioClip inserido automaticamente na AudioTrack (RF08)
na posição exata t = playhead_ms (com suporte a Undo/Redo)
```

---

## 6. Extensibilidade Futura (Preparada via Ports)

Sem adicionar dependências pesadas no MVP, o núcleo já prevê extensões limpas para a Fase 2+:
1. **Captura de Tela Simultânea (PiP):** implementar o trait `VideoSource` para captura de monitor/janela e compor diretamente como `PipVideoOverlay` (`RF06`/`RF07`).
2. **AI Highlight Extraction:** implementar `FrameAnalyzer` pontuando nitidez/foco/atividade e emitindo sugestões de corte ou time-lapse seletivo para a `Timeline`.
3. **Reconhecimento de Gestos (`ort` / ONNX Runtime):** implementar `FrameAnalyzer` rodando inferência leve em frames do fan-out para disparar comandos de domínio (`PauseRecording`, `DiscardLastTake`) sem tocar no teclado.

---

## 7. Architecture Decision Records (ADRs Iniciais)

### ADR-001: Slint 1.x sob `GPL-3.0-only` e Janela Frameless
- **Contexto:** Precisamos de uma UI desktop nativa em Rust, leve, acelerada por GPU, com visual customizado de precisão e sem o overhead de memória de Electron/WebView.
- **Decisão:** Adotar `Slint 1.x` com `no-frame: true`, renderização GPU e licença `GPL-3.0-only` em todo o repositório.
- **Consequências:** Binário compacto e responsivo; obrigatoriedade de manter o projeto compatível com GPLv3 e centralizar 100% do estilo em `ui/theme.slint`.

### ADR-002: Zero Formato Proprietário & Estratégia Híbrida FFmpeg
- **Contexto:** Criadores querem abrir seus vídeos imediatamente no YouTube, Reels, TikTok ou Kwai sem conversão extra ou projetos corrompidos em formatos fechados.
- **Decisão:** Gravar e exportar diretamente em `.mp4` (H.264/HEVC + AAC). Na exportação, usar `-c copy` quando não houver transformações visuais/velocidade/overlays e `filter_complex` quando houver composição.
- **Consequências:** Fluxo extremamente rápido para cortes simples e fidelidade completa para edições avançadas; dependência externa de `ffmpeg` disponível no ambiente ou empacotado na distribuição.

### ADR-003: DDD + Arquitetura Hexagonal em Cargo Workspace
- **Contexto:** Sistemas multimídia tendem a virar monolitos acoplados a callbacks de câmera e widgets de UI, tornando testes impossíveis.
- **Decisão:** Isolar `nitiscut-domain` e `nitiscut-editor` sem nenhuma dependência de hardware/UI/FFmpeg, expondo fronteiras via `trait` (Ports).
- **Consequências:** Testes unitários determinísticos e instantâneos para toda a lógica da timeline magnética, camadas e edição em lote; paralelismo seguro entre agentes trabalhando em crates distintas.

### ADR-004: Concorrência Híbrida (`tokio` + threads dedicadas + `crossbeam`/`flume` + `rayon`)
- **Contexto:** Captura de vídeo em até 4K/60fps (orçamento de 16.6ms por frame) e áudio em tempo real sofrem *jitter* se competirem com o executor assíncrono ou com o loop de eventos da UI.
- **Decisão:** Usar threads dedicadas para captura/mídia conectadas por canais bounded (`crossbeam`/`flume`), `rayon` para pixel-diff paralelo em `nitiscut-motion`, e `tokio` para orquestração assíncrona de processos FFmpeg e I/O.
- **Consequências:** Latência previsível, ausência de travamentos na UI e isolamento claro de falhas.

### ADR-005: Paleta Neutra em Escala de Cinza Puro
- **Contexto:** O caso de uso principal envolve gravação e edição de pintura de miniaturas em 4K, onde subtons azulados ou quentes na interface distorcem o julgamento de cor (efeito de contraste simultâneo).
- **Decisão:** Adotar superfícies estritamente neutras (`#0b0b0c` até `#2c2c33`) e reservar cores saturadas apenas para estado operacional à distância (`rec`, `standby`, `highlight`) e foco da timeline (`timeline-focus`).
- **Consequências:** Interface sóbria, acessível à distância na bancada e fiel às cores do conteúdo gravado.
