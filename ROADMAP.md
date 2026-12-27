# ROADMAP.md — Plano de Execução do MVP (Fase 1) & Evolução

> **Projeto:** NitisCut (`luishperna/nitiscut`)
> **Estratégia:** Execução Spec-Driven em tasks pequenas, atômicas e testáveis, desenhadas para permitir execução paralela segura entre agentes em crates independentes.
> **Regra Obrigatória:** Ao concluir cada `TASK-XX`, produzir o **Resumo Técnico Didático** (conforme `GEMINI.md`).

---

## Mapa de Ondas de Execução Paralela (Waves)

Tasks na mesma **Wave** não modificam os mesmos arquivos/crates e podem ser executadas em paralelo por agentes distintos após a conclusão da Wave anterior:

```text
Wave 1 (Fundação)       : TASK-01 (Workspace + ui/theme.slint)
Wave 2 (Núcleo Domínio) : TASK-02 (nitiscut-domain: Entidades, Camadas, Ports)
Wave 3 (Motores Base)   : TASK-03 (nitiscut-capture) || TASK-04 (nitiscut-motion) || TASK-05 (nitiscut-editor) || TASK-06 (nitiscut-media-io: FFmpeg Builder)
Wave 4 (Mídia & Shell)  : TASK-07 (nitiscut-media-io: Gravação HW + Voiceover) || TASK-08 (nitiscut-ui: Shell Frameless, Viewport & Inspetor Retrátil)
Wave 5 (UI Funcional)   : TASK-09 (UI Modo Gravar) || TASK-10 (UI Modo Editar: Timeline Magnética & Camadas)
Wave 6 (UX Completa)    : TASK-11 (UI Inspetor Contextual, Lote & Ferramentas CapCut) || TASK-12 (UI Voiceover 3..2..1 & Export Modal)
Wave 7 (Integração)     : TASK-13 (Composition Root `nitis-cut`: Wiring Ponta a Ponta)
Wave 8 (Qualidade MVP)  : TASK-14 (Testes de Integração, CI/Qualidade & README de Release)
```

---

## EPIC 1 — Fundação do Workspace & Design System

### `TASK-01`: Setup do Cargo Workspace & `ui/theme.slint`
- **Objetivo:** Inicializar o Cargo Workspace com as 6 crates (`nitiscut-domain`, `nitiscut-capture`, `nitiscut-motion`, `nitiscut-media-io`, `nitiscut-editor`, `nitiscut-ui`), o binário `nitis-cut`, configuração `rustfmt`/`clippy`, `build.rs` do Slint e o arquivo `ui/theme.slint` com 100% dos tokens do Design System.
- **Crates afetadas:** Raiz (`Cargo.toml`, `src/main.rs`), skeletons de `crates/nitiscut-*`, `ui/theme.slint`, `ui/app.slint` (mínimo compilável).
- **RFs atendidos:** Base estrutural para todos os RFs (Design System + janela `no-frame: true`).
- **Dependências:** Nenhuma (primeira task).
- **Paralelismo:** Execução sequencial (bloqueia Wave 2).
- **Critérios de Aceite:**
  - `cargo check --workspace` e `cargo test --workspace` passam com 0 warnings.
  - `ui/theme.slint` contém exatamente todos os tokens definidos em `GEMINI.md` (`canvas`, `surface`, `surface-elevated`, `surface-hover`, `surface-active`, `code-bg`, `border-subtle`, `border-strong`, `ink`, `ink-muted`, `ink-subtle`, `accent`, `accent-hover`, `accent-ink`, `accent-soft`, `timeline-clip`, `timeline-overlay`, `timeline-audio`, `timeline-focus`, `rec`, `rec-soft`, `standby`, `standby-soft`, `highlight`, `highlight-soft`).
  - Janela frameless abre e exibe o fundo `Theme.canvas` (`#0b0b0c`) acelerado por GPU.

---

## EPIC 2 — Domínio Puro (`nitiscut-domain`)

### `TASK-02`: Modelo de Domínio, Camadas & Ports (Traits)
- **Objetivo:** Implementar todas as entidades, Value Objects, Eventos de Domínio, Erros tipados e Traits (Ports) em `nitiscut-domain`, sem nenhuma dependência de UI, hardware ou FFmpeg.
- **Crates afetadas:** `crates/nitiscut-domain`.
- **RFs atendidos:** `RF01`, `RF03`, `RF04`, `RF05`, `RF06`, `RF07`, `RF08`, `RF09`, `RF10` (regras e invariantes de domínio).
- **Dependências:** `TASK-01`.
- **Paralelismo:** Execução sequencial (define os contratos consumidos pela Wave 3).
- **Critérios de Aceite:**
  - `Timeline`, `MagneticTrack`, `VideoClip`, `OverlayLayer`, `OverlayItem` (Text, Image, PipVideo), `AudioTrack`, `AudioClip`, `CaptureProfile` (até 4K@60fps / 1080p@60fps), `MotionConfig` e `ExportPreset` (YouTube 16:9 4K/1080p 30/60fps; Reels/TikTok/Kwai 9:16 1080x1920 30/60fps) implementados.
  - Invariantes de `MagneticTrack` garantem zero lacunas (`RF01`), velocidade válida (`0.5x`–`4.0x`), camada base imutável como fundo (`RF06`) e ordenação estrita de baixo para cima (`RF07`).
  - Traits `VideoSource`, `AudioSource`, `FrameAnalyzer`, `MediaRecorder`, `MediaExporter` e `VoiceoverRecorder` definidos.
  - Cobertura de testes unitários ≥ 90% das invariantes do domínio (`cargo test -p nitiscut-domain`).

---

## EPIC 3 — Motores de Captura, Movimento, Edição e Mídia (Wave 3 — Paralelizável)

### `TASK-03`: Captura de Câmera até 4K/60fps (`nokhwa`) + Toggle de Microfone (`cpal`) & Fan-Out
- **Objetivo:** Implementar enumeração de perfis suportados pela câmera (`4K@60fps`, `4K@30fps`, `1080p@60fps`, `1080p@30fps`) e captura de vídeo via `nokhwa`, captura opcional de áudio via `cpal` com toggle ativo/mudo em tempo real (`RF09`) e distribuição *fan-out* (`Arc<VideoFrame>`) via canais limitados (`crossbeam`/`flume`) com política de *drop-oldest* para preview.
- **Crates afetadas:** `crates/nitiscut-capture`.
- **RFs atendidos:** `RF09`.
- **Dependências:** `TASK-02`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-04`, `TASK-05` e `TASK-06`.**
- **Critérios de Aceite:**
  - Implementa os traits `VideoSource` e `AudioSource` de `nitiscut-domain`.
  - Toggle de microfone (`set_audio_enabled(bool)`) funciona antes e durante a captura sem interromper o stream de vídeo.
  - Testes unitários com *mock source* validam o fan-out multi-consumidor e que um consumidor lento (preview) não bloqueia o produtor.

### `TASK-04`: Motor de Detecção de Movimento Paralelo (`image` + `rayon`) com Pré/Pós-Roll
- **Objetivo:** Implementar `MotionDetector` (implementando `FrameAnalyzer`) que redimensiona frames para análise rápida em grayscale, calcula diferença de pixels em paralelo com `rayon`, e gerencia a máquina de estados `Standby` ↔ `Recording` com Ring Buffer de pré-roll e timer de pós-roll.
- **Crates afetadas:** `crates/nitiscut-motion`.
- **RFs atendidos:** Motor inteligente de auto-corte (base do modo Gravar).
- **Dependências:** `TASK-02`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-03`, `TASK-05` e `TASK-06`.**
- **Critérios de Aceite:**
  - Implementa `FrameAnalyzer` de `nitiscut-domain`.
  - Testes determinísticos com frames sintéticos provam: (a) frames estáticos mantêm `Standby`, (b) mudança acima do threshold dispara `Recording` preservando frames de pré-roll, (c) cessar movimento respeita janela de pós-roll antes de pausar.
  - Benchmark/teste confirma latência de análise por frame < 5ms em resolução de análise reduzida.

### `TASK-05`: Casos de Uso do Editor (`nitiscut-editor`) — Magnético, Seleção, Camadas & Undo/Redo
- **Objetivo:** Implementar a camada de aplicação do editor sobre `Timeline`: corte na agulha (`Dividir`), exclusão com auto-ripple magnético (`RF01`), seleção individual (`RF03`) e em lote (`Selecionar Todos`, `RF04`), aplicação de velocidade/zoom/enquadramento/volume/mudo individual ou em lote (`RF05`), gestão de overlays (`RF06`/`RF07`), inserção de áudio/narração (`RF08`) e histórico completo de Undo/Redo.
- **Crates afetadas:** `crates/nitiscut-editor`.
- **RFs atendidos:** `RF01`, `RF03`, `RF04`, `RF05`, `RF06`, `RF07`, `RF08`.
- **Dependências:** `TASK-02`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-03`, `TASK-04` e `TASK-06`.**
- **Critérios de Aceite:**
  - Zero dependência de UI, hardware ou FFmpeg.
  - Testes unitários cobrem: dividir clipe, excluir clipe do meio verificando fechamento magnético de timestamps, `select_all()` + ajuste de velocidade/zoom em lote, empilhamento de 3 overlays validando Z-order, inserção na `AudioTrack`, e sequência de múltiplos Undo/Redo.

### `TASK-06`: Gerador de Pipeline FFmpeg (`-c copy` vs `filter_complex`) & Presets de Exportação
- **Objetivo:** Implementar em `nitiscut-media-io` o planejador e gerador de argumentos FFmpeg a partir de `Timeline` + `ExportPreset`, escolhendo automaticamente o caminho rápido (`-c copy`) para cortes puros ou `filter_complex` completo (velocidade, zoom, crop 16:9/9:16, overlays empilhados de baixo para cima e mixagem de áudio/narração).
- **Crates afetadas:** `crates/nitiscut-media-io` (módulo `exporter/`).
- **RFs atendidos:** `RF05`, `RF06`, `RF07`, `RF08`, presets YouTube (16:9) e Reels/TikTok/Kwai (9:16).
- **Dependências:** `TASK-02`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-03`, `TASK-04` e `TASK-05`.**
- **Critérios de Aceite:**
  - Função pura de construção de comando FFmpeg testada unitariamente (snapshot tests dos argumentos gerados) sem precisar invocar vídeo real nos testes unitários.
  - Valida seleção automática de `-c copy` quando não há efeitos/overlays/crop/re-encode.
  - Valida grafo `filter_complex` respeitando ordem estrita `base → overlay 1 → ... → overlay N` (`RF07`) e `amix` para `AudioTrack` (`RF08`).

---

## EPIC 4 — Mídia em Tempo Real & Shell da Interface (Wave 4 — Paralelizável)

### `TASK-07`: Gravação em Disco HW-Accelerated & Gravador de Voiceover (`RF10`)
- **Objetivo:** Implementar em `nitiscut-media-io` o `FfmpegRecorder` (implementando `MediaRecorder`, com detecção de encoder HW NVENC/QSV/AMF e fallback `libx264`, escrevendo `.mp4` padrão) e o `CpalVoiceoverRecorder` (implementando `VoiceoverRecorder` para gravação de narração sincronizada `RF10`).
- **Crates afetadas:** `crates/nitiscut-media-io` (módulos `recorder/` e `voiceover/`).
- **RFs atendidos:** `RF09`, `RF10`.
- **Dependências:** `TASK-06`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-08`.**
- **Critérios de Aceite:**
  - Detecção automática de encoder disponível (`h264_nvenc`, `h264_qsv`, `h264_amf`, fallback `libx264`).
  - Finalização limpa do processo FFmpeg garantindo atom `moov` válido no `.mp4` (arquivo reproduzível imediatamente).
  - `VoiceoverRecorder` inicia/para sob comando, retorna duração e caminho do arquivo gravado prontos para inserção na `AudioTrack`.

### `TASK-08`: Shell da UI Slint — Janela Frameless, Navegação 2 Modos, Viewport Amplo & Inspetor Retrátil
- **Objetivo:** Construir a estrutura principal da UI em `nitiscut-ui` e `ui/`: barra superior customizada (arrastar janela, minimizar/maximizar/fechar, seletor `[ Gravar ] | [ Editar ]`, botão principal `Exportar`), viewport de vídeo maximizado e painel inspetor lateral retrátil em 1 clique (`RF02`).
- **Crates afetadas:** `crates/nitiscut-ui`, `ui/app.slint`, `ui/components/titlebar.slint`, `ui/components/viewport.slint`, `ui/components/inspector_shell.slint`.
- **RFs atendidos:** `RF02`.
- **Dependências:** `TASK-01`, `TASK-02`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-07`.**
- **Critérios de Aceite:**
  - 100% das cores consumidas de `ui/theme.slint` (zero hex hardcoded).
  - Alternância fluida entre `[ Gravar ]` e `[ Editar ]`.
  - Botão de recolher/expandir o inspetor lateral funciona em ambos os modos, expandindo o viewport automaticamente.

---

## EPIC 5 — Interfaces dos Modos Gravar e Editar (Wave 5 — Paralelizável)

### `TASK-09`: UI do Modo `[ Gravar ]` — Preview, Status Semântico, Motion Config & Toggle de Microfone (`RF09`)
- **Objetivo:** Implementar a tela e o ViewModel do modo Gravar: preview em tempo real no viewport, indicador operacional legível à distância (`REC` `#ef4444`, `STANDBY` `#f59e0b`, `HIGHLIGHT` `#10b981`), timecode em `code-bg` (`#0e0e10`), toggle explícito de microfone (`RF09`) e controles de sensibilidade/pré-roll/pós-roll no inspetor retrátil.
- **Crates afetadas:** `ui/views/record_view.slint`, `crates/nitiscut-ui/src/record_vm.rs`.
- **RFs atendidos:** `RF02`, `RF09`.
- **Dependências:** `TASK-08`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-10`.**
- **Critérios de Aceite:**
  - Toggle de áudio visível e acessível antes e durante a gravação.
  - Indicadores de estado usam exatamente os tokens semânticos (`Theme.rec`, `Theme.standby`, `Theme.highlight`).
  - Callbacks desacoplados prontos para receber eventos do backend sem acoplar captura à UI.

### `TASK-10`: UI do Modo `[ Editar ]` — Timeline Magnética, Playhead & Camadas (`RF01`, `RF06`, `RF07`, `RF08`)
- **Objetivo:** Implementar o componente de Timeline em Slint e seu ViewModel: régua de tempo, agulha (`timeline-focus` `#38bdf8`), trilha base magnética (`timeline-clip` `#1f242d`) sem lacunas (`RF01`), camadas de overlay empilhadas acima da base (`timeline-overlay` `#23212e`, `RF06`/`RF07`) e trilha dedicada de áudio na base (`timeline-audio` `#182623`, `RF08`).
- **Crates afetadas:** `ui/views/edit_view.slint`, `ui/components/timeline.slint`, `crates/nitiscut-ui/src/timeline_vm.rs`.
- **RFs atendidos:** `RF01`, `RF06`, `RF07`, `RF08`.
- **Dependências:** `TASK-05`, `TASK-08`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-09`.**
- **Critérios de Aceite:**
  - Renderização fiel da hierarquia visual: Overlays (topo) → Vídeo Base Magnético (meio) → Áudio/Narração (base).
  - Clique em clipe seleciona e destaca borda com `Theme.timeline-focus` (`#38bdf8`).
  - Arrastar/clicar na régua atualiza a posição da agulha (playhead) e o timecode.

---

## EPIC 6 — Ferramentas de Edição, Voiceover & Exportação (Wave 6 — Paralelizável)

### `TASK-11`: UI do Inspetor Contextual, Seleção em Lote (`Ctrl+A`) & Barra Estilo CapCut
- **Objetivo:** Implementar a barra de ferramentas enxuta (`Dividir`, `Excluir`, `Velocidade`, `Zoom/Enquadramento 16:9 / 9:16`, `Mutar/Volume`, `Adicionar Texto`, `Adicionar Imagem`, `Adicionar Vídeo PiP`), o botão/atalho `Selecionar Todos` (`Ctrl+A`, `RF04`) e o painel inspetor contextual (`RF03`) que exibe controles do clipe selecionado ou modo de edição em lote.
- **Crates afetadas:** `ui/components/edit_toolbar.slint`, `ui/components/clip_inspector.slint`, `crates/nitiscut-ui/src/editor_vm.rs`.
- **RFs atendidos:** `RF03`, `RF04`, `RF05`.
- **Dependências:** `TASK-10`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-12`.**
- **Critérios de Aceite:**
  - Ao selecionar 1 clipe, inspetor exibe claramente Velocidade (`0.5x`–`4x`), Zoom/Enquadramento, Mudo/Volume e Exclusão (`RF03`).
  - Ao acionar `Selecionar Todos` (`Ctrl+A`), todos os clipes ficam selecionados e o inspetor sinaliza modo "Edição em Lote (N clipes)" aplicando alterações a todos (`RF04`).
  - Ações de overlay criam automaticamente camada superior (`RF06`/`RF07`).

### `TASK-12`: UI de Narração Sincronizada (`3..2..1`) & Modal de Exportação MP4
- **Objetivo:** Implementar o botão `Gravar Voz` com overlay visual de contagem regressiva (`3..2..1`), feedback ativo em `Theme.rec` (`#ef4444`) durante a narração (`RF10`), e o modal de Exportação com presets prontos (`YouTube 16:9 4K/1080p 30/60fps`, `Reels / TikTok / Kwai 9:16 1080x1920 30/60fps`), barra de progresso e feedback de conclusão em `Theme.highlight` (`#10b981`).
- **Crates afetadas:** `ui/components/voiceover_overlay.slint`, `ui/components/export_modal.slint`, `crates/nitiscut-ui/src/export_vm.rs`.
- **RFs atendidos:** `RF08`, `RF10`, Exportação multi-plataforma MP4.
- **Dependências:** `TASK-10`.
- **Paralelismo:** **Pode rodar em paralelo com `TASK-11`.**
- **Critérios de Aceite:**
  - Fluxo visual completo `Gravar Voz` → contagem `3..2..1` → gravação sincronizada → parada e exibição do clipe na trilha de áudio (`RF08`/`RF10`).
  - Modal de exportação permite escolher destino `.mp4`, preset de plataforma e acompanhar progresso/cancelamento.

---

## EPIC 7 — Integração Ponta a Ponta & Release do MVP

### `TASK-13`: Composition Root (`nitis-cut`) — Wiring Completo de Captura, Movimento, Editor, Voiceover e Exportação
- **Objetivo:** Conectar todas as crates no binário `src/main.rs`: runtime `tokio`, pipeline de captura + fan-out + detecção de movimento + gravação `.mp4`, transição automática da gravação concluída para o modo `[ Editar ]`, playback sincronizado com `Gravar Voz` (`RF10`) e execução real da exportação FFmpeg.
- **Crates afetadas:** `src/` (binário `nitis-cut`), ajustes finos de integração se necessários.
- **RFs atendidos:** Todos (`RF01`–`RF10`) integrados ponta a ponta.
- **Dependências:** `TASK-03`, `TASK-04`, `TASK-07`, `TASK-09`, `TASK-11`, `TASK-12`.
- **Paralelismo:** Execução sequencial (convergência das waves anteriores).
- **Critérios de Aceite:**
  - Fluxo completo funcional: Abrir app → Gravar com detecção de movimento (com/sem microfone `RF09`) → Abrir no modo Editar → Dividir/excluir magneticamente (`RF01`) → Ajustar velocidade/zoom em lote (`RF04`) → Adicionar overlay (`RF06`/`RF07`) → Gravar narração sincronizada (`RF10`) → Exportar `.mp4` 16:9 e 9:16 reproduzível.
  - Nenhum travamento da UI durante gravação ou exportação.

### `TASK-14`: Suíte de Testes de Integração, CI (GitHub Actions) & `README.md` de Portfólio
- **Objetivo:** Configurar pipeline de CI (`.github/workflows/ci.yml` rodando `fmt`, `clippy`, `test` em Windows/Linux/macOS), testes de integração end-to-end com mídia sintética (FFmpeg) e criar o `README.md` profissional de apresentação do projeto open source.
- **Crates afetadas:** `.github/workflows/ci.yml`, `tests/`, `README.md`.
- **RFs atendidos:** Garantia de qualidade e documentação pública do MVP.
- **Dependências:** `TASK-13`.
- **Paralelismo:** Execução final.
- **Critérios de Aceite:**
  - `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` e `cargo test --workspace` 100% verdes.
  - CI configurado e validado.
  - `README.md` com visão do produto, arquitetura, instruções de build e licença `GPL-3.0-only`.

---

## EPIC 8 — Gestão de Projetos por Pasta, Câmera Sob Demanda & Gravação Multi-Take

### `TASK-15`: `ProjectWorkspace` no Domínio (`nitiscut-domain`) — Zero Formato Proprietário
- **Objetivo:** Modelar o conceito de Projeto baseado em pasta padrão (`<root>/<projeto>/takes/`, `voiceovers/`, `exports/`) em `nitiscut-domain`, com enumeração determinística de `takes/*.mp4` e geração sequencial de nomes (`take_001.mp4`, `take_002.mp4`, ...).
- **Crates afetadas:** `crates/nitiscut-domain`.
- **Critérios de Aceite:** Testes unitários validam sanitização de nomes, caminhos de subpastas e ordenação de takes.

### `TASK-16`: Tela Inicial `[ Projetos ]` & Navegação `[ Projetos ] | [ Gravar ] | [ Editar ]`
- **Objetivo:** Criar a tela inicial de projetos (`ui/views/projects_view.slint`) permitindo criar novo projeto ou continuar projetos salvos (mostrando contagem de takes `.mp4`), e atualizar a `TitleBar` com indicador do projeto ativo.
- **Crates afetadas:** `ui/views/projects_view.slint`, `ui/components/titlebar.slint`, `ui/app.slint`, `crates/nitiscut-ui`.
- **Critérios de Aceite:** App inicia na tela `[ Projetos ]` (câmera desligada); 100% dos tokens vindos de `ui/theme.slint`.

### `TASK-17`: Câmera Sob Demanda (Modo Gravar Only) & Gravação Contínua Multi-Take
- **Objetivo:** Ligar câmera/microfone apenas quando `active-mode == Gravar` e desligar imediatamente ao sair para `[ Editar ]` ou `[ Projetos ]`; manter gravação armada gerando múltiplos `take_NNN.mp4` dentro da pasta `takes/` do projeto sem redirecionar automaticamente para `[ Editar ]` (transição apenas por ação explícita do usuário).
- **Crates afetadas:** `src/runtime.rs`, `src/main.rs`, `crates/nitiscut-ui`.
- **Critérios de Aceite:** Câmera desliga ao sair de `[ Gravar ]`; múltiplos takes ficam salvos na pasta do projeto e carregam automaticamente na timeline ao abrir o projeto ou ir para `[ Editar ]`.

---

## EPIC 9 — Timeline Profissional, Overlays Interativos & PiP ao Vivo (Concluído)

### `TASK-18`: Playback Contínuo no Scrub & Overlays Interativos (`Texto`, `Imagem`, `PiP`)
- **Objetivo:** Manter a reprodução rodando ao arrastar ou clicar na **playhead** durante o playback (política *latest-wins* no canal do player); tornar todas as camadas superiores clicáveis, arrastáveis (timeline e viewport) e editáveis no Inspetor Contextual (conteúdo do texto, fonte, duração, escala, exclusão), com seletor nativo de arquivos (`rfd`) para Imagem/PiP e decodificação ao vivo de vídeo PiP (`ActivePipStream`).
- **Crates afetadas:** `crates/nitiscut-domain`, `crates/nitiscut-editor`, `crates/nitiscut-ui`, `ui/`, `src/runtime.rs`.
- **Critérios de Aceite:** Arrastar playhead durante playback não pausa o vídeo; textos, imagens e vídeos PiP renderizam ao vivo no viewport respeitando `RF07`; `VecModel` atualizado in-place preserva arraste fluido sem travamentos.

### `TASK-19`: Timeline com Filmstrip de Frames, Régua Inteira & Controles de Trilha (`Lock` / `Eye`)
- **Objetivo:** Exibir tira horizontal de 5 frames reais em cada take da trilha base (filmstrip O(1)), régua superior com timecodes SMPTE fechados em segundos inteiros (`00:00:00:00`, `00:00:01:00`, ...) e controles por trilha de **Bloquear** (`lock` / `unlock`) e **Ocultar Visualização** (`eye` / `eye-off`).
- **Crates afetadas:** `crates/nitiscut-domain`, `crates/nitiscut-editor`, `crates/nitiscut-ui`, `ui/components/timeline.slint`, `ui/icons/`, `src/runtime.rs`.
- **Critérios de Aceite:** Trilhas bloqueadas rejeitam qualquer seleção/arraste/corte/edição; ocultar trilha remove sua renderização do viewport imediatamente.

### `TASK-20`: Reordenação Magnética por Arraste, Trim nas Bordas & Botão de Dividir na Agulha
- **Objetivo:** Permitir segurar e arrastar takes para trocar sua ordem na trilha magnética (`RF01`), arrastar bordas esquerda/direita para encurtar/estender cortes dentro de `0..=source_duration_ms`, estender a agulha até a base da timeline com botão flutuante de corte (`scissors.svg`) acoplado, e exibir durações em segundos fechados (`4s`, `23s`).
- **Crates afetadas:** `crates/nitiscut-domain`, `crates/nitiscut-editor`, `crates/nitiscut-ui`, `ui/components/timeline.slint`, `src/runtime.rs`.
- **Critérios de Aceite:** Testes unitários cobrem trim de bordas, limites de duração original e reordenação magnética sem lacunas (`cargo test --workspace` 100% verde).

---

## EPIC 10 — Auto-Update Seguro & Pipeline de Release (GitHub Releases)

### `TASK-21`: Auto-Update Seguro nas Configurações (GitHub Releases + Ed25519 + SHA-256 + Inno Setup)
- **Objetivo:** Permitir verificar, baixar e instalar novas versões do NitisCut diretamente pela aba `Sobre` nas Configurações usando GitHub Releases gratuitos, com validação criptográfica de manifesto (`latest.json` + `latest.json.sig` via Ed25519), verificação SHA-256 do instalador, proteção contra downgrade (SemVer) e pipeline automatizado de release (`.github/workflows/release.yml`).
- **Crates afetadas:** `crates/nitiscut-domain`, `ui/components/settings_modal.slint`, `ui/app.slint`, `src/updater.rs`, `src/main.rs`, `examples/release_signer.rs`, `packaging/windows/nitis-cut.iss`, `.github/workflows/release.yml`.
- **Critérios de Aceite:**
  - Domínio puro valida SemVer (bloqueia downgrade), URL HTTPS restrita ao repositório oficial e formato SHA-256 com testes unitários.
  - Assinatura Ed25519 do manifesto e hash SHA-256 do instalador são verificados antes de executar qualquer binário.
  - Instalação bloqueada se houver gravação ou exportação em andamento; progresso e erros exibidos na UI sem travar a thread Slint.
  - Workflow `.github/workflows/release.yml` compila, gera instalador Inno Setup (`NitisCut-<ver>-windows-x64-setup.exe` + `NitisCut-Windows-Setup.exe`), assina `latest.json` e publica na GitHub Release.

---

## EPIC 11 — Edição Automática Local (Auto-Timelapse)

### `TASK-22`: Edição Automática Local (Auto-Timelapse com Seleção Estratificada `Início → Meio → Fim`)
- **Objetivo:** Permitir que o usuário aplique auto-edição 100% local (sem IA) sobre os takes da timeline para gerar timelapses (ex.: pintura em `16x`), removendo automaticamente trechos sem movimentação ou com pouca mudança visual, respeitando velocidade e duração alvo com distribuição cronológica estratificada (`Início → Meio → Fim`), refletindo todos os cortes na timeline magnética (`RF01`) como uma única ação reversível via `Ctrl+Z`, com card flutuante de configuração e card de progresso (percentual + tempo estimado + cancelamento) na identidade visual `ui/theme.slint`.
- **Crates afetadas:** `crates/nitiscut-domain`, `crates/nitiscut-motion`, `crates/nitiscut-media-io`, `crates/nitiscut-editor`, `crates/nitiscut-ui`, `ui/`, `src/runtime.rs`, `src/main.rs`.
- **Critérios de Aceite:**
  - Domínio puro define `AutoEditConfig`, `AutoEditMode::Timelapse`, `AutoEditSensitivity`, `AutoEditTargetDuration`, `MotionSample`, `AutoEditSegment`, `AutoEditProgress`, `AutoEditSummary` e o port `MediaMotionScanner`.
  - Motor `nitiscut-motion` segmenta trechos ativos combinando movimento imediato + mudança real contra frame-âncora, funde pausas curtas, descarta ruídos e aplica seleção estratificada cronológica (`Início → Meio → Fim`) quando há duração alvo fixa, com testes unitários determinísticos.
  - Scanner em `nitiscut-media-io` analisa `.mp4` em alta velocidade via FFmpeg (`-hwaccel auto`, `fps=2`, `160x90`, `gray`, pipe `rawvideo`) com reporte contínuo de progresso/ETA e suporte a cancelamento imediato.
  - `nitiscut-editor` aplica os segmentos na `MagneticTrack` como 1 único snapshot de Undo/Redo.
  - UI exibe ícone `sparkles.svg` na `EditToolbar`, card flutuante de configuração e card de progresso estilo tela de carregamento usando exclusivamente tokens de `ui/theme.slint`.

---

## EPIC 12 — Importação de Áudio por URL

### `TASK-23`: Importar Áudio por URL (YouTube, SoundCloud, TikTok, Links Diretos & Spotify via YouTube Music)
- **Objetivo:** Permitir importar músicas e efeitos sonoros na trilha de áudio (`RF08`) a partir de uma URL (YouTube, YouTube Music, SoundCloud, TikTok, Bandcamp, links diretos `.mp3`/`.wav`/`.m4a` e links de faixa do Spotify resolvidos via metadados públicos no YouTube Music), baixando o arquivo localmente para a pasta `audios/` do projeto (zero formato proprietário, edição 100% offline após o download), acessível por um popover no ícone de música da `EditToolbar` (`Do computador` | `Por URL`).
- **Crates afetadas:** `crates/nitiscut-domain`, `crates/nitiscut-media-io`, `crates/nitiscut-ui`, `ui/`, `src/audio_url.rs`, `src/runtime.rs`, `src/main.rs`.
- **Critérios de Aceite:**
  - Domínio puro (`nitiscut-domain`) valida/classifica URLs (`YouTube`, `SoundCloud`, `Spotify`, `DirectAudioFile`, `SupportedPlatform`), rejeita esquemas inseguros e playlists do Spotify com mensagens claras, e sanitiza nomes de arquivo locais.
  - `nitiscut-media-io` resolve `yt-dlp` (variável de ambiente, pasta do executável, pasta gerenciada de ferramentas ou `PATH`), constrói argumentos seguros (`--`, `--no-playlist`, `--ffmpeg-location`) e interpreta progresso/título com testes unitários determinísticos.
  - Runtime baixa links diretos via `ureq` ou invoca `yt-dlp` + `ffmpeg` (baixando `yt-dlp` sob demanda na primeira execução caso ausente), salva em `<projeto>/audios/`, suporta cancelamento imediato e adiciona o clipe na trilha de áudio na posição da agulha com extração de waveform.
  - UI reutiliza o ícone `music.svg` na `EditToolbar` com popover flutuante (`Do computador` / `Por URL`) e modal de importação por URL com progresso/cancelamento usando exclusivamente tokens de `ui/theme.slint`.

---

## Matriz de Rastreabilidade (`RF01` – `RF10`)

| Requisito | Descrição Resumida | Tasks Responsáveis |
| :--- | :--- | :--- |
| **RF01** | Timeline Magnética (Auto-Ripple) | `TASK-02`, `TASK-05`, `TASK-10`, `TASK-13` |
| **RF02** | Viewport Amplo & Painel Retrátil | `TASK-08`, `TASK-09`, `TASK-10` |
| **RF03** | Edição Contextual por Clipe | `TASK-02`, `TASK-05`, `TASK-11`, `TASK-13` |
| **RF04** | Seleção em Lote (`Selecionar Todos` / `Ctrl+A`) | `TASK-02`, `TASK-05`, `TASK-11`, `TASK-13` |
| **RF05** | Ferramentas Essenciais Estilo CapCut | `TASK-02`, `TASK-05`, `TASK-06`, `TASK-11`, `TASK-13` |
| **RF06** | Camada Base Padrão (Overlays acima) | `TASK-02`, `TASK-05`, `TASK-06`, `TASK-10`, `TASK-11` |
| **RF07** | Empilhamento Visual Estrito (Baixo → Cima) | `TASK-02`, `TASK-05`, `TASK-06`, `TASK-10` |
| **RF08** | Camada Dedicada de Áudio na Base | `TASK-02`, `TASK-05`, `TASK-06`, `TASK-10`, `TASK-12` |
| **RF09** | Toggle de Áudio na Gravação | `TASK-02`, `TASK-03`, `TASK-07`, `TASK-09`, `TASK-13` |
| **RF10** | Narração Sincronizada (`3..2..1` + Voiceover) | `TASK-02`, `TASK-07`, `TASK-12`, `TASK-13` |

---

## Visão Futura — Fase 2+ (Pós-MVP, desacoplada via Ports)
- **EPIC F2-1:** Captura de Tela Simultânea (Picture-in-Picture) via novo adapter `VideoSource`.
- **EPIC F2-2:** AI Highlight Extraction (pontuação de nitidez/atividade e time-lapse seletivo) via `FrameAnalyzer`.
- **EPIC F2-3:** Reconhecimento de Gestos sem toque via ONNX Runtime (`ort`) implementando `FrameAnalyzer` para pausar/descartar takes na bancada.
