(() => {
  const dict = window.EXPOSE_DESK_I18N || {};
  const saved = localStorage.getItem('expose-desk-lang');
  let lang = saved || ((navigator.language || '').toLowerCase().startsWith('zh') ? 'zh' : 'en');

  function apply(next) {
    lang = dict[next] ? next : 'en';
    localStorage.setItem('expose-desk-lang', lang);
    document.documentElement.lang = lang === 'zh' ? 'zh-CN' : 'en';
    const t = dict[lang];
    document.querySelectorAll('[data-i18n]').forEach((el) => {
      const key = el.getAttribute('data-i18n');
      if (t[key]) el.textContent = t[key];
    });
    const toggle = document.getElementById('lang-toggle');
    if (toggle) toggle.textContent = lang === 'zh' ? 'EN' : '中文';
  }

  document.getElementById('lang-toggle')?.addEventListener('click', () => {
    apply(lang === 'zh' ? 'en' : 'zh');
  });

  document.querySelectorAll('.copy-btn').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const target = btn.getAttribute('data-copy');
      const text = target ? document.getElementById(target)?.textContent?.trim() : '';
      if (!text) return;
      try {
        await navigator.clipboard.writeText(text);
        const old = btn.textContent;
        btn.textContent = dict[lang]['common.copied'] || 'Copied';
        setTimeout(() => { btn.textContent = dict[lang]['common.copy'] || old; }, 1400);
      } catch {
        // Ignore clipboard errors in restricted contexts.
      }
    });
  });

  apply(lang);
})();
