// Bareed website behaviour, shared by every language. Text comes from the page.
(function () {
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
      image.alt = tab.dataset.alt || tab.textContent;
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
      themeSwitch.querySelector('span').textContent = light ? d.toDark : d.toLight;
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
