// Bareed website behaviour, shared by every language. Text comes from the page.
(function () {
  // Icons with tooltips (owner rule). An icon-only control or state icon carries
  // data-tip and an aria-label in the page's language; its role="tooltip" text is the
  // same words (plus data-shortcut). The tooltip shows on hover and on keyboard focus,
  // hides on leave, blur, scroll and Escape, and lives in one body-level layer.
  const tipLayer = document.createElement('div');
  tipLayer.className = 'tip-layer';
  document.body.appendChild(tipLayer);
  let tipCount = 0;
  function refreshTip(el) {
    let tip = el.tipEl;
    if (!tip) {
      tip = document.createElement('span');
      tip.className = 'tip';
      tip.setAttribute('role', 'tooltip');
      tip.id = 'tip-' + ++tipCount;
      tip.innerHTML = '<span class="tip-text"></span>';
      if (el.dataset.shortcut) {
        const kbd = document.createElement('kbd');
        kbd.className = 'tip-kbd';
        kbd.textContent = el.dataset.shortcut;
        tip.appendChild(kbd);
      }
      const lang = el.closest('[lang]');
      if (lang) tip.lang = lang.lang;
      tipLayer.appendChild(tip);
      el.tipEl = tip;
      el.setAttribute('aria-describedby', tip.id);
    }
    tip.firstChild.textContent = el.getAttribute('aria-label') || '';
  }
  document.querySelectorAll('[data-tip]').forEach(refreshTip);
  function hideTips() {
    tipLayer.querySelectorAll('.tip.open').forEach(t => t.classList.remove('open'));
  }
  function showTip(el) {
    const tip = el.tipEl;
    if (!tip) return;
    hideTips();
    tip.classList.add('open');
    const r = (el.querySelector('.tip-at') || el).getBoundingClientRect();
    const w = tip.offsetWidth, h = tip.offsetHeight;
    const left = Math.min(Math.max(4, r.left + r.width / 2 - w / 2), Math.max(4, innerWidth - w - 4));
    const below = r.bottom + 6;
    tip.style.left = left + 'px';
    tip.style.top = (below + h > innerHeight - 4 ? Math.max(4, r.top - 6 - h) : below) + 'px';
  }
  const tipAnchor = node => (node instanceof Element ? node.closest('[data-tip]') : null);
  addEventListener('pointerover', e => { const a = tipAnchor(e.target); if (a) showTip(a); });
  addEventListener('pointerout', e => {
    const from = tipAnchor(e.target);
    if (from && from !== tipAnchor(e.relatedTarget)) hideTips();
  });
  addEventListener('focusin', e => {
    const a = tipAnchor(e.target);
    if (a && a.matches(':focus-visible')) showTip(a); else hideTips();
  });
  addEventListener('focusout', hideTips);
  addEventListener('scroll', hideTips, {passive: true});
  addEventListener('keydown', e => { if (e.key === 'Escape') hideTips(); });

  const pattern = document.getElementById('pattern');
  const example = document.getElementById('example');
  // Use bounded wildcard matching so entered patterns never become regular expressions.
  function matchesSubject(value, glob) {
    const text = Array.from(value.toLowerCase());
    let row = [true, ...text.map(() => false)];
    for (const token of glob.trim().toLowerCase()) {
      const next = [token === '*' && row[0]];
      text.forEach((letter, i) => {
        next.push(token === '*' ? next[i] || row[i + 1] : row[i] && (token === '?' || token === letter));
      });
      row = next;
    }
    return row[text.length];
  }
  if (pattern && example) {
    const items = document.querySelectorAll('.try-rule li');
    const first = pattern.value;
    const second = example.dataset.pattern;
    const label = example.dataset.label || 'Try {}';
    const showMatches = () => {
      items.forEach(item => {
        const match = matchesSubject(item.textContent, pattern.value);
        item.classList.toggle('matches', match);
        item.setAttribute('aria-label', item.textContent + ', ' + (match ? example.dataset.yes || 'matches' : example.dataset.no || 'no match'));
      });
    };
    pattern.addEventListener('input', showMatches);
    example.onclick = () => {
      pattern.value = pattern.value === second ? first : second;
      example.textContent = label.replace('{}', pattern.value === second ? first : second);
      showMatches();
    };
    showMatches();
  }

  const viewer = document.getElementById('viewer');
  const spotlight = document.querySelector('.app-window');
  const tabs = document.querySelectorAll('.tour button');
  tabs.forEach(tab => {
    tab.onclick = () => {
      tabs.forEach(item => item.setAttribute('aria-pressed', String(tab === item)));
      const image = spotlight.querySelector('img');
      image.src = tab.dataset.shot;
      image.alt = tab.dataset.alt || tab.getAttribute('aria-label');
      spotlight.setAttribute('aria-label', (spotlight.dataset.enlarge || 'Enlarge {}').replace('{}', image.alt));
      if (spotlight.getBoundingClientRect().top < 0) spotlight.scrollIntoView({block: 'center'});
    };
  });

  const themeSwitch = document.querySelector('.theme-switch');
  if (themeSwitch) {
    themeSwitch.onclick = () => {
      const light = themeSwitch.getAttribute('aria-pressed') !== 'true';
      const d = themeSwitch.dataset;
      const img = themeSwitch.querySelector('img');
      img.src = light ? d.lightSrc : d.darkSrc;
      document.querySelector('.folder-view img').src = img.src;
      img.alt = light ? d.lightAlt : d.darkAlt;
      themeSwitch.setAttribute('aria-pressed', String(light));
      themeSwitch.setAttribute('aria-label', light ? d.toDarkLabel : d.toLightLabel);
      themeSwitch.querySelector('.ts-sun').hidden = light;
      themeSwitch.querySelector('.ts-moon').hidden = !light;
      refreshTip(themeSwitch);
    };
  }

  document.querySelectorAll('.shot:not(.theme-switch)').forEach(button => {
    button.onclick = () => {
      const source = button.querySelector('img');
      const image = viewer.querySelector('img');
      image.src = source.src;
      image.alt = source.alt;
      viewer.showModal();
    };
  });
  viewer.onclick = () => viewer.close();

  // Scroll reveals
  const targets = document.querySelectorAll('.bento-grid');
  if ('IntersectionObserver' in window) {
    const observer = new IntersectionObserver((entries, obs) => {
      entries.forEach(entry => {
        if (entry.isIntersecting) {
          entry.target.classList.add('in-view');
          obs.unobserve(entry.target);
        }
      });
    }, {threshold: 0.2});
    targets.forEach(el => observer.observe(el));
  } else {
    targets.forEach(el => el.classList.add('in-view'));
  }

  // FAQ accordion
  document.querySelectorAll('.faq-trigger').forEach(btn => {
    btn.addEventListener('click', () => {
      const item = btn.closest('.faq-item');
      const answer = item.querySelector('.faq-answer');
      const open = !item.classList.contains('open');
      item.classList.toggle('open', open);
      btn.setAttribute('aria-expanded', String(open));
      answer.style.maxHeight = open ? answer.scrollHeight + 'px' : null;
    });
  });
})();
