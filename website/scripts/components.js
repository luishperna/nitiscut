/* NitisCut Reusable Native Web Components (Light DOM, zero dependencies)
 * Eliminates Header/Footer duplication across static HTML pages while keeping
 * full CSS cascade, semantic landmarks (<header>, <nav>, <footer>), and a11y.
 * License: GPL-3.0-only
 */

(() => {
  'use strict';

  const FALLBACK_DOWNLOAD_URL =
    'https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe';

  class NitisCutHeader extends HTMLElement {
    connectedCallback() {
      const page = this.getAttribute('page') || 'home';
      const isGuide = page === 'guide';
      const homePrefix = isGuide ? 'index.html' : '';

      this.innerHTML = `
        <div class="scroll-progress" aria-hidden="true">
          <div class="scroll-progress__bar"></div>
        </div>
        <header class="site-header">
          <div class="container header-inner">
            <a class="brand" href="${isGuide ? 'index.html' : '#top'}" aria-label="NitisCut">
              <img src="assets/logo.svg" alt="" width="22" height="22" />
              <span class="brand__wordmark">Nitis<span class="brand__cut">Cut</span></span>
              <span class="brand__version" data-release-version>v0.2.3</span>
            </a>

            <nav class="nav-links" aria-label="Navegação principal">
              <a href="${homePrefix}#workflow" data-i18n="navWorkflow">Como funciona</a>
              <a href="${homePrefix}#features" data-i18n="navFeatures">Recursos</a>
              <a href="guia.html"${isGuide ? ' aria-current="page" style="color: var(--color-ink)"' : ''} data-i18n="navGuide">Guia de Uso</a>
            </nav>

            <div class="header-actions">
              <a class="mobile-guide-link" href="${isGuide ? 'index.html' : 'guia.html'}" data-i18n="${isGuide ? 'guideBackHomeShort' : 'navGuide'}">${isGuide ? 'Início' : 'Guia de Uso'}</a>
              <div class="lang-toggle" role="group" aria-label="Idioma / Language">
                <button type="button" data-lang-btn="pt" aria-pressed="true">PT</button>
                <button type="button" data-lang-btn="en" aria-pressed="false">EN</button>
              </div>
              <a
                class="btn btn--primary btn--sm"
                href="${FALLBACK_DOWNLOAD_URL}"
                data-download-link
                data-i18n="navDownload"
              >
                Baixar
              </a>
            </div>
          </div>
        </header>
      `;
    }
  }

  class NitisCutFooter extends HTMLElement {
    connectedCallback() {
      const page = this.getAttribute('page') || 'home';
      const isGuide = page === 'guide';
      const navLink = isGuide
        ? '<a href="index.html" data-i18n="guideBackHome">Voltar para o início</a>'
        : '<a href="guia.html" data-i18n="footerGuide">Guia de Uso</a>';

      this.innerHTML = `
        <footer class="site-footer">
          <div class="container footer-inner">
            <div class="footer-brand">
              <img src="assets/logo.svg" alt="" width="18" height="18" />
              <strong class="brand__wordmark">Nitis<span class="brand__cut">Cut</span></strong>
              <span aria-hidden="true">·</span>
              <span data-i18n="footerBuilt">Open Source · GPL-3.0</span>
            </div>
            <nav class="footer-links" aria-label="Links do rodapé">
              ${navLink}
              <a href="https://github.com/luishperna/nitiscut" target="_blank" rel="noopener noreferrer">GitHub</a>
              <a href="https://luishperna.com" target="_blank" rel="noopener noreferrer">luishperna.com</a>
            </nav>
          </div>
        </footer>
      `;
    }
  }

  if (!customElements.get('nitiscut-header')) {
    customElements.define('nitiscut-header', NitisCutHeader);
  }
  if (!customElements.get('nitiscut-footer')) {
    customElements.define('nitiscut-footer', NitisCutFooter);
  }
})();
