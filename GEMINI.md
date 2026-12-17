# GEMINI.md — Diretrizes de Engenharia & Regras do Projeto NitisCut

> **Identidade do Projeto:** **NitisCut** (`luishperna/nitis-cut`)
> **Binário Principal:** `nitis-cut`
> **Licença:** `GPL-3.0-only` (obrigatória devido ao uso do Slint Open Source)
> **Propósito:** Gravador inteligente desktop com auto-corte por detecção de movimento e editor de vídeo embutido simplificado, voltado a processos criativos (ex.: pintura de miniaturas em 4K) e publicação rápida para YouTube (16:9), Instagram Reels, TikTok e Kwai (9:16).

Este arquivo define as **regras inegociáveis** de arquitetura, design system, requisitos funcionais, qualidade de código e fluxo de trabalho para qualquer agente de IA ou engenheiro contribuindo com o **NitisCut**.

---

## 1. Fluxo de Trabalho Spec-Driven & Modo Mentoria Técnica (OBRIGATÓRIO)

1. **Planejamento Antes de Codar:** Nunca implemente features ou refatorações amplas sem que estejam rastreadas no `ROADMAP.md` ou em uma especificação aprovada pelo mantenedor. Respeite estritamente o escopo da `TASK-XX` ativa.
2. **Modo Mentoria Técnica (Obrigatório ao final de cada etapa/task concluída):**
   Sempre que concluir uma etapa ou tarefa relevante, entregue obrigatoriamente um **Resumo Técnico Didático** contendo:
   - **O que foi implementado e por quê:** decisões arquiteturais, padrões DDD aplicados e trade-offs de memória, latência ou concorrência em Rust.
   - **Como os módulos se comunicam:** fluxo de dados, ownership/borrowing, canais ou traits envolvidos na entrega.
   - **Pontos de atenção e conceitos aprofundados:** conceitos específicos de Rust, Slint, FFmpeg ou concorrência utilizados ali para aprofundar o domínio técnico do mantenedor.
3. **Sem Overengineering & Zero Formato Proprietário:**
   - Trabalhe diretamente com arquivos `.mp4` padrão (H.264/HEVC + AAC) na gravação e na exportação.
   - Não invente containers binários proprietários para o projeto ou mídia.

---

## 2. Arquitetura DDD & Regras do Cargo Workspace

O projeto utiliza um **Cargo Workspace modular** baseado em **Domain-Driven Design (DDD)** e **Arquitetura Hexagonal (Ports & Adapters)**:

| Crate | Papel Arquitetural | Dependências Permitidas |
| :--- | :--- | :--- |
| `nitiscut-domain` | Núcleo puro: Entidades, Value Objects, Eventos de Domínio, Erros de Domínio e Ports (`trait`). | Apenas crates puras utilitárias (`thiserror`, `uuid`, `serde` se necessário). **PROIBIDO** depender de `slint`, `nokhwa`, `cpal`, `ffmpeg`, `tokio`, `image` ou qualquer crate interna. |
| `nitiscut-capture` | Adaptador de entrada: captura de vídeo (`nokhwa`) e áudio opcional (`cpal`, `RF09`) com *fan-out* de frames. | `nitiscut-domain`, `nokhwa`, `cpal`, `crossbeam`/`flume`, `thiserror`, `tracing`. |
| `nitiscut-motion` | Serviço de análise: detecção paralela de movimento (`image` + `rayon`) com pré-roll e pós-roll. | `nitiscut-domain`, `image`, `rayon`, `crossbeam`/`flume`, `thiserror`, `tracing`. |
| `nitiscut-media-io` | Adaptador de saída/mídia: gravação em disco via FFmpeg (NVENC/QuickSync/AMF), exportação (`-c copy` e `filter_complex`) e gravação de narração ao vivo (`cpal`, `RF10`). | `nitiscut-domain`, `cpal`, `tokio`, `thiserror`, `tracing`. |
| `nitiscut-editor` | Camada de aplicação / Casos de uso: timeline magnética (`RF01`), seleção individual e em lote (`RF03`/`RF04`), empilhamento de camadas (`RF06`–`RF08`), Undo/Redo. | `nitiscut-domain`, `thiserror`, `tracing`. **PROIBIDO** depender de `slint`, `nokhwa`, `cpal` ou invocar FFmpeg diretamente (usar Ports). |
| `nitiscut-ui` | Adaptador de apresentação (`Slint 1.x`): ViewModels, callbacks e telas `.slint` consumindo estritamente `ui/theme.slint`. | `nitiscut-domain`, `nitiscut-editor` (via facades/comandos), `slint`, `crossbeam`/`flume`. |
| `nitis-cut` (binário raiz) | *Composition Root*: inicialização de logging, injeção de dependências (wiring dos adapters nos ports), gestão do runtime e bootstrap da janela Slint. | Todas as crates `nitiscut-*`, `tokio`, `tracing-subscriber`. |

### Regras Rígidas de Isolamento (PROIBIÇÕES)
- **UI Desacoplada:** `nitiscut-ui` **NUNCA** pode importar `nokhwa`, `cpal`, `image`, `rayon` ou executar processos `ffmpeg`. A UI apenas dispara intenções (comandos) e renderiza estado (ViewModels / propriedades Slint).
- **Domínio Puro:** `nitiscut-domain` deve compilar e passar 100% dos testes unitários sem câmera, sem microfone, sem FFmpeg e sem GPU.
- **Extensibilidade via Ports:** Toda fronteira de captura (`VideoSource`, `AudioSource`), análise (`FrameAnalyzer`) e exportação (`MediaExporter`) deve ser modelada como `trait` em `nitiscut-domain` para suportar futuramente captura de tela (PiP), AI Highlight Extraction e reconhecimento de gestos via ONNX Runtime (`ort`).

---

## 3. Design System Oficial (`ui/theme.slint`)

A interface segue estética neutra, calibrada e funcional inspirada em suítes profissionais de edição e *color grading*:
- **Escala de cinza puro** sem subtons quentes ou frios, para não distorcer a percepção das cores reais da pintura de miniaturas no vídeo.
- **Cores saturadas reservadas exclusivamente** para foco da timeline e estados operacionais legíveis à distância na bancada.
- **Janela sem bordas (`no-frame: true`)** com renderização acelerada por GPU.

### Tokens Obrigatórios (`ui/theme.slint`)
**PROIBIDO** usar códigos hexadecimais hardcoded em arquivos `.slint` de componentes/telas. Todos os componentes devem importar `Theme` de `ui/theme.slint`.

- **Superfícies Neutras:**
  - `canvas`: `#0b0b0c` — Fundo profundo (área da timeline e viewport)
  - `surface`: `#131316` — Painéis laterais, barra superior e inspetor
  - `surface-elevated`: `#1b1b1f` — Cards internos, dropdowns e modais
  - `surface-hover`: `#232329` — Estado hover em controles
  - `surface-active`: `#2c2c33` — Controle pressionado / track selecionada
  - `code-bg`: `#0e0e10` — Display de timecode `00:00:00:00` e métricas técnicas
- **Bordas e Divisores (`1px`):**
  - `border-subtle`: `#1f1f24` — Separação estrutural entre painéis
  - `border-strong`: `#32323a` — Bordas de inputs, sliders e foco
- **Tipografia e Ícones:**
  - `ink`: `#f2f2f5` — Texto principal e ícones ativos
  - `ink-muted`: `#9898a2` — Rótulos de configuração e controles secundários
  - `ink-subtle`: `#63636e` — Marcações da régua de tempo e metadados
- **Acento de Precisão (Edição, Timeline e Ação Principal):**
  - `accent`: `#f2f2f5` — Botão principal Exportar e controles primários
  - `accent-hover`: `#ffffff`
  - `accent-ink`: `#0b0b0c`
  - `accent-soft`: `#ffffff14`
  - `timeline-clip`: `#1f242d` — Blocos de vídeo na trilha principal
  - `timeline-overlay`: `#23212e` — Blocos de camada superior (texto/imagem/PiP)
  - `timeline-audio`: `#182623` — Blocos da camada de áudio/narração
  - `timeline-focus`: `#38bdf8` — Borda de seleção do clipe ativo e playhead/agulha
- **Semântica do Motor de Movimento e Áudio (Leitura à Distância):**
  - `rec`: `#ef4444` / `rec-soft`: `#ef444422` — Gravando vídeo ou voz ativa
  - `standby`: `#f59e0b` / `standby-soft`: `#f59e0b22` — Pausado / Aguardando movimento
  - `highlight`: `#10b981` / `highlight-soft`: `#10b98122` — Trecho relevante / Exportação concluída

---

## 4. Requisitos Funcionais Obrigatórios (`RF01` – `RF10`)

Navegação principal no cabeçalho em **2 Modos**: `[ Gravar ]` | `[ Editar ]`.
Presets nativos de exportação MP4 (H.264/HEVC + AAC): **YouTube (16:9 4K/1080p, 30/60fps)** e **Instagram Reels / TikTok / Kwai (9:16 Vertical 1080x1920, 30/60fps)**.

| ID | Requisito | Regra de Implementação |
| :--- | :--- | :--- |
| **RF01** | Timeline Magnética (Auto-Ripple) | Dividir, excluir ou mover clipes na trilha principal fecha lacunas automaticamente; nunca existem gaps vazios na `MagneticTrack`. |
| **RF02** | Viewport Amplo & Painel Retrátil | Em ambos os modos (`Gravar` e `Editar`), o viewport ocupa a maior área possível; o painel inspetor lateral abre/fecha com 1 clique. |
| **RF03** | Edição Contextual por Clipe | Clicar em um clipe na timeline exibe suas opções exclusivas no inspetor contextual: Velocidade, Zoom/Enquadramento, Mudo/Volume e Exclusão. |
| **RF04** | Seleção em Lote | Ação `Selecionar Todos` (`Ctrl+A`) seleciona todos os clipes simultaneamente e aplica ajustes em lote (ex.: velocidade ou zoom em toda a sequência). |
| **RF05** | Ferramentas Essenciais Estilo CapCut | Barra enxuta: `Dividir` (na agulha), `Excluir Trecho`, `Velocidade` (`0.5x`–`4x`), `Zoom / Enquadramento` (16:9 e 9:16), `Mutar / Volume` e inserção de overlays (`Texto`, `Imagem`, `Vídeo secundário / PiP`). |
| **RF06** | Camada Base Padrão | O vídeo original capturado permanece sempre na camada principal (base visual). Qualquer overlay adicionado entra automaticamente em uma camada superior. |
| **RF07** | Ordem de Empilhamento (Baixo → Cima) | Hierarquia visual estrita de baixo para cima: a camada mais alta renderiza por cima de todas as camadas inferiores. |
| **RF08** | Camada Dedicada de Áudio | Trilha dedicada para áudio externo e narração posicionada como a última camada na base da timeline quando adicionada. |
| **RF09** | Controle de Áudio na Gravação | No modo `Gravar`, toggle claro para ativar/desativar captura de microfone antes e durante a gravação. |
| **RF10** | Narração Sincronizada (Voiceover) | No modo `Editar`, botão `Gravar Voz` inicia contagem `3..2..1`, reproduz o vídeo na timeline em tempo real e grava o microfone simultaneamente na camada de áudio (`RF08`). |

---

## 5. Padrões de Código Rust & Qualidade

1. **Segurança e Erros:**
   - Proibido `.unwrap()` ou `.expect()` em código de produção (permitido apenas em testes unitários ou invariantes comprovadas com comentário `// SAFETY:` ou justificativa explícita).
   - Use `thiserror` para erros tipados nas bibliotecas (`nitiscut-*`) e `anyhow` apenas no binário `nitis-cut`.
2. **Concorrência & Performance Multimídia:**
   - **Nunca bloqueie** a thread da UI Slint nem o runtime assíncrono `tokio` com trabalho pesado de CPU (análise de frames ou encoding).
   - Use canais limitados (*bounded channels* via `crossbeam-channel` ou `flume`) entre captura, preview e análise de movimento com política explícita de *backpressure* (ex.: descartar frame antigo no preview, nunca travar a escrita de gravação).
   - Use `Arc<[u8]>` ou buffers reutilizáveis para *fan-out* de frames até **4K/60fps** (e 1080p/60fps), evitando cópias desnecessárias na heap.
   - Use `rayon` exclusivamente em `nitiscut-motion` para processamento paralelo de pixels em resolução reduzida.
3. **Qualidade Automatizada (Antes de cada Commit/PR):**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
4. **Builds de Release e Instaladores Apenas Sob Demanda (OBRIGATÓRIO):**
   - **NUNCA** execute builds de release (`cargo build --release`) nem scripts de empacotamento/instalador (`packaging/windows/build-windows.ps1`, Inno Setup, etc.) automaticamente após alterações de código.
   - Gere o build de release / instalador **somente quando o usuário pedir explicitamente**.

---

## 6. Padrões de Commit & Pull Request

Utilizamos **Conventional Commits** em inglês ou português consistente (preferencialmente inglês técnico no histórico Git, conforme padrão open source):

```text
<type>(<scope>): <subject>

# Exemplos:
feat(domain): add magnetic track auto-ripple invariants (RF01)
feat(ui): create neutral dark theme tokens in ui/theme.slint
fix(motion): preserve pre-roll ring buffer on rapid re-trigger
docs(architecture): document ffmpeg filter_complex layer stacking
```

- **Tipos aceitos:** `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `chore`, `ci`, `build`.
- **Scopes recomendados:** `domain`, `capture`, `motion`, `media-io`, `editor`, `ui`, `app`, `workspace`, `docs`.
- **Licença:** Todo arquivo-fonte criado deve respeitar a licença `GPL-3.0-only` do repositório.
