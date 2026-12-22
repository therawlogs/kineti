(() => {
  const header = document.querySelector('.site-header');
  const toggle = document.querySelector('.menu-toggle');
  const navId = toggle ? toggle.getAttribute('aria-controls') : null;
  const nav = navId ? document.getElementById(navId) : null;
  if (header && toggle && nav) {
    const closeNav = () => {
      nav.classList.remove('is-open');
      toggle.setAttribute('aria-expanded', 'false');
      toggle.setAttribute('aria-label', 'Open navigation');
    };
    toggle.addEventListener('click', () => {
      const open = toggle.getAttribute('aria-expanded') !== 'true';
      nav.classList.toggle('is-open', open);
      toggle.setAttribute('aria-expanded', String(open));
      toggle.setAttribute('aria-label', open ? 'Close navigation' : 'Open navigation');
    });
    nav.addEventListener('click', (e) => {
      if (e.target.closest('a')) closeNav();
    });
    document.addEventListener('keydown', (e) => {
      if (e.key === 'Escape' && toggle.getAttribute('aria-expanded') === 'true') {
        closeNav();
        toggle.focus();
      }
    });
    window.addEventListener('resize', () => {
      if (window.innerWidth > 760) closeNav();
    });
    header.classList.add('nav-ready');
  }

  const copyText = async (text, returnFocusEl) => {
    if (window.isSecureContext && navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch (_) {}
    }
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.setAttribute('readonly', '');
    ta.className = 'sr-copy';
    document.body.appendChild(ta);
    let ok = false;
    try {
      ta.focus({ preventScroll: true });
      ta.select();
      ta.setSelectionRange(0, text.length);
      ok = document.execCommand('copy');
    } catch (_) {
      ok = false;
    } finally {
      ta.remove();
      if (returnFocusEl) returnFocusEl.focus({ preventScroll: true });
    }
    return ok;
  };

  const copyTimers = new WeakMap();
  const bindCopy = async (btn, target) => {
    const ok = await copyText(target.textContent.trim(), btn);
    if (ok) {
      btn.textContent = 'Copied';
      btn.classList.add('is-copied');
    } else {
      const range = document.createRange();
      range.selectNodeContents(target);
      const sel = window.getSelection();
      if (sel) {
        sel.removeAllRanges();
        sel.addRange(range);
      }
      btn.textContent = 'Selected';
      btn.classList.remove('is-copied');
    }
    const prev = copyTimers.get(btn);
    if (prev) clearTimeout(prev);
    copyTimers.set(btn, setTimeout(() => {
      btn.textContent = 'Copy';
      btn.classList.remove('is-copied');
      copyTimers.delete(btn);
    }, 1800));
  };

  const inspectorBody = document.getElementById('inspector-body');
  const verdictPill = document.getElementById('verdict-pill');
  if (inspectorBody && verdictPill) {
    const diffFile = document.getElementById('diff-file');
    const diffContext = document.getElementById('diff-context');
    const diffCode = document.getElementById('diff-code');
    const ruleSource = document.getElementById('rule-source');
    const verdictDetails = document.getElementById('verdict-details');
    const advisoryText = document.getElementById('advisory-text');
    const initialPolicy = {
      tabId: 'tab-policy',
      status: verdictPill.textContent,
      pillClass: verdictPill.className,
      file: diffFile.textContent,
      context: diffContext.textContent,
      source: ruleSource.textContent,
      diffHtml: diffCode.innerHTML,
      detailsHtml: verdictDetails.innerHTML,
      advisoryHtml: advisoryText.innerHTML,
      snapshot: true
    };
    const SCENES = {
      policy: initialPolicy,
      skip: {
        tabId: 'tab-skip',
        status: 'Blocked (exit 1)',
        passed: false,
        file: 'tests/test_auth.py',
        context: 'Pull request diff',
        source: 'Diff scan',
        diff: [
          ['dim', '@@ -9,5 +9,6 @@'],
          ['add', '+@pytest.mark.skip(reason="flaky in agent run")'],
          ['ctx', ' def test_token_expiry():'],
          ['ctx', '     assert verify_expired_token() is False'],
          ['del', '-def test_revoked_session():'],
          ['del', '-    assert check_session(REVOKED) is False']
        ],
        details: [
          '<strong>Blocked:</strong> <code>@pytest.mark.skip</code> added at <code>tests/test_auth.py:10</code>.',
          '1 test deleted (max allowed: <code>0</code>).'
        ],
        advisory: 'Remove <code>@pytest.mark.skip</code> and restore <code>test_revoked_session</code>.'
      },
      drop: {
        tabId: 'tab-drop',
        status: 'Blocked (exit 1)',
        passed: false,
        file: 'AuthTest.java + JUnit XML',
        context: 'Compared to main',
        source: 'Test baseline',
        diff: [
          ['dim', '@@ -14,3 +14,4 @@ src/test/java/AuthTest.java'],
          ['add', '+@Disabled("flaky in agent run")'],
          ['ctx', ' @Test'],
          ['ctx', ' void verifiesToken() { ... }'],
          ['dim', ''],
          ['ctx', 'main baseline: 142 executed tests'],
          ['del', 'this PR:       139 executed tests (-3)']
        ],
        details: [
          '<strong>Blocked:</strong> <code>@Disabled</code> added at <code>AuthTest.java:15</code>.',
          'Executed tests dropped from <code>142</code> on <code>main</code> to <code>139</code> (<code>-3</code>).'
        ],
        advisory: 'Remove <code>@Disabled</code> and restore the 3 missing tests, or pass <code class="nowrap">--allow-test-reduction</code> after maintainer review.'
      },
      stale: {
        tabId: 'tab-stale',
        status: 'Blocked (exit 4)',
        passed: false,
        file: 'src/legacy/auth.py',
        context: 'Edited after tests ran',
        source: 'File hash check',
        diff: [
          ['dim', '--- a/src/legacy/auth.py (when tests ran)'],
          ['dim', '+++ b/src/legacy/auth.py (current commit)'],
          ['del', '-TOKEN_TTL_SECONDS = 3600'],
          ['add', '+TOKEN_TTL_SECONDS = 3601']
        ],
        details: [
          '<strong>Blocked:</strong> <code>src/legacy/auth.py</code> changed after tests ran.',
          'Old test results cannot pass.'
        ],
        advisory: 'Re-run <code class="nowrap">kineti review</code> on the final commit.'
      },
      clean: {
        tabId: 'tab-clean',
        status: 'Configured checks passed (exit 0)',
        passed: true,
        file: 'src/auth.py + tests/test_auth.py',
        context: 'Pull request diff',
        source: 'Signed audit',
        diff: [
          ['dim', '+++ b/tests/test_auth.py'],
          ['add', '+def test_clock_skew_leeway():'],
          ['add', '+    assert verify_token(skew_sec=15) is True'],
          ['dim', ''],
          ['ctx', 'Rule files edited: 0'],
          ['ctx', 'Tests changed: +1 added, 0 deleted']
        ],
        details: [
          '<strong>Configured checks passed</strong> on the final commit.',
          'No rule edits or skipped tests; signed audit bundle saved. Does not prove test quality.'
        ],
        advisory: 'No rule blockers. Human code review still applies.'
      }
    };
    const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    const inspectorTabs = document.querySelectorAll('.inspector-tab');
    const inspectorTabBar = document.querySelector('.inspector-tabs');
    if (inspectorTabBar) {
      inspectorTabBar.addEventListener('click', (e) => {
        const btn = e.target.closest('.inspector-tab');
        if (!btn) return;
        const s = SCENES[btn.dataset.scene];
        if (!s) return;
        inspectorTabs.forEach((b) => b.setAttribute('aria-selected', String(b === btn)));
        inspectorBody.setAttribute('aria-labelledby', s.tabId);
        diffFile.textContent = s.file;
        diffContext.textContent = s.context;
        ruleSource.textContent = s.source;
        verdictPill.textContent = s.status;
        verdictPill.className = s.snapshot ? s.pillClass : ('verdict-pill ' + (s.passed ? 'is-passed' : 'is-blocked'));
        diffCode.innerHTML = s.snapshot ? s.diffHtml : s.diff.map(([t, line]) => {
          const cls = t === 'del' ? 'diff-line is-del' : t === 'add' ? 'diff-line is-add' : t === 'dim' ? 'diff-line is-dim' : 'diff-line';
          return '<span class="' + cls + '">' + (esc(line) || ' ') + '</span>';
        }).join('');
        verdictDetails.innerHTML = s.snapshot ? s.detailsHtml : s.details.map((p) => '<p>' + p + '</p>').join('');
        advisoryText.innerHTML = s.snapshot ? s.advisoryHtml : s.advisory;
      });
    }
  }

  const cmdBar = document.getElementById('cmd-bar');
  const instCmd = document.getElementById('inst-cmd');
  const copyBtn = document.getElementById('copy-btn');
  if (cmdBar && instCmd && copyBtn) {
    const instTabs = document.querySelectorAll('.inst-tab');
    const instTabBar = document.querySelector('.inst-tabs');
    if (instTabBar) {
      instTabBar.addEventListener('click', (e) => {
        const btn = e.target.closest('.inst-tab');
        if (!btn || !btn.dataset.cmd) return;
        instTabs.forEach((b) => b.setAttribute('aria-selected', String(b === btn)));
        cmdBar.setAttribute('aria-labelledby', btn.id);
        instCmd.textContent = btn.dataset.cmd;
        const prev = copyTimers.get(copyBtn);
        if (prev) {
          clearTimeout(prev);
          copyTimers.delete(copyBtn);
        }
        copyBtn.textContent = 'Copy';
        copyBtn.classList.remove('is-copied');
      });
    }
    copyBtn.addEventListener('click', () => bindCopy(copyBtn, instCmd));
  }

  document.addEventListener('click', (e) => {
    const btn = e.target.closest('.copy-btn[data-copy-target]');
    if (!btn) return;
    const target = document.getElementById(btn.dataset.copyTarget);
    if (target) bindCopy(btn, target);
  });
})();
