/* NitisCut Landing Page & Guide Interactions
 * Works on both http/https and local file:// preview (no ES module CORS block).
 * - Lenis smooth scroll + scroll progress bar + subtle hero parallax
 * - Reliable scroll-center tracking for the 4-step storytelling cards + click/keyboard
 * - Dynamic GitHub Release metadata fetch with safe fallback
 * - Bilingual PT-BR / EN switcher
 * License: GPL-3.0-only
 */

(() => {
  'use strict';

  const TRANSLATIONS = window.NITISCUT_TRANSLATIONS || { pt: {}, en: {} };
  const REPO = 'luishperna/nitiscut';
  const FALLBACK_DOWNLOAD_URL = `https://github.com/${REPO}/releases/latest/download/NitisCut-Windows-Setup.exe`;
  const GITHUB_API_RELEASE_URL = `https://api.github.com/repos/${REPO}/releases/latest`;

  const prefersReducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const scrollListeners = [];

  /* -----------------------------------------------------------------------
   * 1. Internationalization (PT-BR / EN)
   * ----------------------------------------------------------------------- */
  function detectInitialLang() {
    try {
      const stored = localStorage.getItem('nitiscut_lang');
      if (stored === 'pt' || stored === 'en') return stored;
    } catch {
      /* ignore storage errors */
    }
    const navLang = (navigator.language || 'pt').toLowerCase();
    return navLang.startsWith('pt') ? 'pt' : 'en';
  }

  function applyLang(lang) {
    const dict = TRANSLATIONS[lang] || TRANSLATIONS.pt;
    const isGuide = document.body.getAttribute('data-page') === 'guide';
    document.documentElement.lang = lang === 'pt' ? 'pt-BR' : 'en';
    document.title = (isGuide ? dict.guidePageTitle : dict.pageTitle) || document.title;

    const metaDesc = document.querySelector('meta[name="description"]');
    if (metaDesc) {
      metaDesc.setAttribute('content', (isGuide ? dict.guidePageDesc : dict.pageDesc) || '');
    }

    document.querySelectorAll('[data-i18n]').forEach((el) => {
      const key = el.getAttribute('data-i18n');
      if (key && dict[key] !== undefined) {
        el.textContent = dict[key];
      }
    });

    document.querySelectorAll('[data-lang-btn]').forEach((btn) => {
      const isCurrent = btn.getAttribute('data-lang-btn') === lang;
      btn.setAttribute('aria-pressed', String(isCurrent));
    });

    try {
      localStorage.setItem('nitiscut_lang', lang);
    } catch {
      /* ignore */
    }
  }

  function initLanguageSwitcher() {
    applyLang(detectInitialLang());
    document.querySelectorAll('[data-lang-btn]').forEach((btn) => {
      btn.addEventListener('click', () => {
        const next = btn.getAttribute('data-lang-btn');
        if (next === 'pt' || next === 'en') {
          applyLang(next);
        }
      });
    });
  }

  /* -----------------------------------------------------------------------
   * 2. Lenis Smooth Scroll & Scroll Progress
   * ----------------------------------------------------------------------- */
  function initSmoothScroll() {
    const rootStyle = document.documentElement.style;

    const onScrollTick = (scrollY, limit) => {
      const progress = limit > 0 ? Math.min(1, Math.max(0, scrollY / limit)) : 0;
      rootStyle.setProperty('--scroll-progress', progress.toFixed(4));

      const heroRatio = Math.min(1, Math.max(0, scrollY / Math.max(window.innerHeight, 600)));
      rootStyle.setProperty('--hero-parallax', heroRatio.toFixed(4));

      for (const fn of scrollListeners) {
        fn();
      }
    };

    if (!prefersReducedMotion && typeof window.Lenis === 'function') {
      const lenis = new window.Lenis({
        duration: 1.05,
        easing: (t) => Math.min(1, 1.001 - Math.pow(2, -10 * t)),
        smoothWheel: true,
        touchMultiplier: 1.4,
      });

      lenis.on('scroll', ({ scroll, limit }) => {
        onScrollTick(scroll, limit);
      });

      const raf = (time) => {
        lenis.raf(time);
        requestAnimationFrame(raf);
      };
      requestAnimationFrame(raf);

      document.querySelectorAll('a[href^="#"]').forEach((anchor) => {
        anchor.addEventListener('click', (e) => {
          const id = anchor.getAttribute('href');
          if (!id || id === '#') return;
          const target = document.querySelector(id);
          if (!target) return;
          e.preventDefault();
          lenis.scrollTo(target, { offset: -76 });
        });
      });
    } else {
      const onNativeScroll = () => {
        const limit = document.documentElement.scrollHeight - window.innerHeight;
        onScrollTick(window.scrollY, limit);
      };
      window.addEventListener('scroll', onNativeScroll, { passive: true });
      onNativeScroll();
    }
  }

  /* -----------------------------------------------------------------------
   * 3. Staggered Scroll Reveals
   * ----------------------------------------------------------------------- */
  function initReveals() {
    const items = document.querySelectorAll('[data-reveal]');
    if (prefersReducedMotion || !('IntersectionObserver' in window)) {
      items.forEach((el) => el.classList.add('is-visible'));
      return;
    }

    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const delay = Number(entry.target.getAttribute('data-reveal-delay') || 0);
          if (delay > 0) {
            entry.target.style.transitionDelay = `${delay}ms`;
          }
          entry.target.classList.add('is-visible');
          observer.unobserve(entry.target);
        }
      },
      { threshold: 0.1 }
    );

    items.forEach((el) => observer.observe(el));
  }

  /* -----------------------------------------------------------------------
   * 4. Sticky 4-Chapter Storytelling (tracks step closest to viewport center)
   * ----------------------------------------------------------------------- */
  function initStorytelling() {
    const steps = Array.from(document.querySelectorAll('[data-story-step]'));
    const panels = Array.from(document.querySelectorAll('[data-story-panel]'));
    if (!steps.length || !panels.length) return;

    let activeIndex = -1;
    let manualLockUntil = 0;

    const setActive = (index) => {
      if (index === activeIndex || index < 0 || index >= steps.length) return;
      activeIndex = index;
      steps.forEach((s, i) => {
        const active = i === index;
        s.classList.toggle('is-active', active);
        s.setAttribute('aria-current', active ? 'step' : 'false');
      });
      panels.forEach((p, i) => {
        p.classList.toggle('is-active', i === index);
        p.setAttribute('aria-hidden', String(i !== index));
      });
    };

    const syncFromScroll = () => {
      if (Date.now() < manualLockUntil) return;
      const focusY = window.innerHeight * 0.44;
      let bestIdx = 0;
      let bestDist = Infinity;
      for (let i = 0; i < steps.length; i += 1) {
        const rect = steps[i].getBoundingClientRect();
        const mid = rect.top + rect.height / 2;
        const dist = Math.abs(mid - focusY);
        if (dist < bestDist) {
          bestDist = dist;
          bestIdx = i;
        }
      }
      setActive(bestIdx);
    };

    setActive(0);

    steps.forEach((step, idx) => {
      step.addEventListener('click', () => {
        manualLockUntil = Date.now() + 900;
        setActive(idx);
      });
      step.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          manualLockUntil = Date.now() + 900;
          setActive(idx);
        }
      });
    });

    scrollListeners.push(syncFromScroll);
    window.addEventListener('resize', syncFromScroll, { passive: true });
    syncFromScroll();
  }

  /* -----------------------------------------------------------------------
   * 5. Active Table-of-Contents Highlight on User Guide (guia.html)
   * ----------------------------------------------------------------------- */
  function initGuideToc() {
    const tocLinks = Array.from(document.querySelectorAll('.guide-toc__list a'));
    if (!tocLinks.length) return;

    const sections = tocLinks
      .map((a) => document.querySelector(a.getAttribute('href')))
      .filter(Boolean);

    const syncToc = () => {
      const focusY = window.innerHeight * 0.28;
      let activeId = sections[0]?.id || '';
      for (const sec of sections) {
        if (sec.getBoundingClientRect().top <= focusY) {
          activeId = sec.id;
        }
      }
      tocLinks.forEach((a) => {
        a.classList.toggle('is-active', a.getAttribute('href') === `#${activeId}`);
      });
    };

    scrollListeners.push(syncToc);
    syncToc();
  }

  /* -----------------------------------------------------------------------
   * 6. Interactive 16:9 / 9:16 Framing Demo in Hero
   * ----------------------------------------------------------------------- */
  function initHeroDemo() {
    const buttons = Array.from(document.querySelectorAll('[data-demo-ratio]'));
    const canvas = document.querySelector('[data-demo-canvas]');
    if (!buttons.length || !canvas) return;

    const resLabel = document.querySelector('[data-demo-res]');
    const badgeLabel = document.querySelector('[data-demo-badge]');
    const centerLabel = document.querySelector('[data-demo-center]');
    const formatLabel = document.querySelector('[data-demo-format]');

    const applyRatio = (ratio) => {
      const vertical = ratio === 'vertical';
      canvas.setAttribute('data-ratio', vertical ? 'vertical' : 'horizontal');
      buttons.forEach((b) => {
        b.setAttribute('aria-pressed', String(b.getAttribute('data-demo-ratio') === ratio));
      });
      if (resLabel) resLabel.textContent = vertical ? '2160×3840 · 60fps · H.264' : '3840×2160 · 60fps · H.264';
      if (badgeLabel) badgeLabel.textContent = vertical ? '9:16' : '16:9';
      if (centerLabel) centerLabel.textContent = vertical ? '2160 × 3840' : '3840 × 2160';
      if (formatLabel) formatLabel.textContent = vertical ? '9:16 Vertical' : '16:9 Horizontal';
    };

    buttons.forEach((btn) => {
      btn.addEventListener('click', () => applyRatio(btn.getAttribute('data-demo-ratio') || 'horizontal'));
    });
  }

  /* -----------------------------------------------------------------------
   * 7. Dynamic Latest Release Info (Version + Installer Size)
   * ----------------------------------------------------------------------- */
  function formatMegabytes(bytes) {
    if (!bytes || bytes <= 0) return '';
    return `${Math.round(bytes / (1024 * 1024))} MB`;
  }

  async function hydrateReleaseMetadata() {
    const versionEls = document.querySelectorAll('[data-release-version]');
    const sizeEls = document.querySelectorAll('[data-release-size]');
    const downloadLinks = document.querySelectorAll('[data-download-link]');

    downloadLinks.forEach((a) => {
      a.setAttribute('href', FALLBACK_DOWNLOAD_URL);
    });

    try {
      const res = await fetch(GITHUB_API_RELEASE_URL, {
        headers: { Accept: 'application/vnd.github+json' },
      });
      if (!res.ok) return;
      const data = await res.json();
      const tag = typeof data.tag_name === 'string' ? data.tag_name : '';
      const setupAsset = Array.isArray(data.assets)
        ? data.assets.find((a) => typeof a.name === 'string' && a.name.endsWith('-windows-x64-setup.exe'))
        : null;

      if (tag) {
        versionEls.forEach((el) => {
          el.textContent = tag;
        });
      }
      if (setupAsset && typeof setupAsset.size === 'number') {
        const mb = formatMegabytes(setupAsset.size);
        sizeEls.forEach((el) => {
          el.textContent = `· ${mb}`;
        });
      }
      if (setupAsset && typeof setupAsset.browser_download_url === 'string') {
        downloadLinks.forEach((a) => {
          a.setAttribute('href', setupAsset.browser_download_url);
        });
      }
    } catch {
      /* Graceful fallback to static version + permanent NitisCut-Windows-Setup.exe link */
    }
  }

  document.addEventListener('DOMContentLoaded', () => {
    initLanguageSwitcher();
    initSmoothScroll();
    initReveals();
    initHeroDemo();
    initStorytelling();
    initGuideToc();
    hydrateReleaseMetadata();
  });
})();
