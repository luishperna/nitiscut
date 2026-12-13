# Contribuindo com o NitisCut (`luishperna/nitis-cut`)

Obrigado pelo interesse em contribuir com o **NitisCut**! Este projeto é um software desktop open source em Rust sob licença **GPL-3.0-only**, desenhado com foco em arquitetura limpa (DDD), alta performance multimídia e experiência intuitiva para criadores.

Antes de abrir uma issue ou Pull Request, leia `GEMINI.md`, `ARCHITECTURE.md` e `ROADMAP.md` para compreender as decisões arquiteturais e os limites de cada crate.

---

## 1. Pré-requisitos de Desenvolvimento

- **Rust Toolchain:** Rust estável mais recente via `rustup` (`rustc`, `cargo`, `rustfmt`, `clippy`).
- **FFmpeg:** binário `ffmpeg` disponível no `PATH` do sistema (recomendado FFmpeg 6.x+ com suporte a encoders de hardware NVENC/QSV/AMF ou `libx264`).
- **Dependências de Sistema Operacional:**
  - **Windows:** Visual Studio Build Tools (C++), Windows SDK (Media Foundation para `nokhwa` e WASAPI para `cpal`).
  - **Linux:** `pkg-config`, `libv4l-dev`, `libasound2-dev`, dependências de janela/GPU do Slint (`libfontconfig1-dev`, `libxkbcommon-dev`, etc.).
  - **macOS:** Xcode Command Line Tools (AVFoundation e CoreAudio).

---

## 2. Fluxo de Trabalho (Fork, Branch e Pull Request)

1. Faça um fork do repositório `luishperna/nitis-cut` e crie uma branch a partir da `main`:
   ```bash
   git checkout -b feat/task-02-domain-core
   ```
2. Mantenha cada PR pequeno, focado em uma única `TASK-XX` ou correção bem delimitada.
3. Siga estritamente **Conventional Commits**:
   - `feat(domain): add magnetic track auto-ripple invariants`
   - `fix(capture): avoid blocking camera loop when preview channel is full`
   - `docs(roadmap): update acceptance criteria for TASK-06`
4. Antes de abrir o PR, execute todas as verificações locais:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```

---

## 3. Checklist Arquitetural Obrigatório para PRs

Todo Pull Request será revisado contra estas regras:

- [ ] **Isolamento DDD respeitado:** `nitiscut-domain` não importa UI, hardware, `tokio`, `image` ou FFmpeg; `nitiscut-ui` não importa `nokhwa`, `cpal` nem invoca `ffmpeg`.
- [ ] **Design System (`ui/theme.slint`):** alterações de UI não contêm cores hexadecimais hardcoded e preservam a paleta neutra de cinza puro.
- [ ] **Qualidade Rust:** zero `.unwrap()` / `.expect()` em código de produção; erros tipados com `thiserror` nas bibliotecas.
- [ ] **Testes:** toda regra de domínio ou caso de uso novo possui testes unitários determinísticos.
- [ ] **Conformidade de Licença:** o código submetido é compatível com `GPL-3.0-only`.

---

## 4. Reportando Bugs e Propondo Funcionalidades

- **Bugs:** informe sistema operacional, versão do Rust, versão do FFmpeg, modelo da câmera/microfone (se aplicável) e passos claros para reproduzir.
- **Novas Funcionalidades:** abra uma issue descrevendo o problema do criador e como a proposta se encaixa nos Ports/Bounded Contexts existentes (sem introduzir formatos proprietários).

---

## 5. Código de Conduta e Licenciamento

Esperamos respeito, colaboração técnica objetiva e ambiente acolhedor em todas as discussões e revisões de código.

Ao contribuir com o **NitisCut**, você concorda que suas contribuições serão licenciadas sob a **GNU General Public License v3.0 (`GPL-3.0-only`)**, conforme o arquivo `LICENSE` na raiz do repositório.
