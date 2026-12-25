// The Connect page: a device sends the code from the computer, shows the number
// it gets, and waits until the owner has typed that number there.
//
// Test: node --test src/devices/connect.test.mjs

(async function () {
  const TEXTS = {
    wrong_code: 'That code is not right. Compare it with the one on your computer.',
    too_many_tries: 'Too many wrong codes. Make a new code on your computer.',
    code_ended: 'This code has ended. Make a new one on your computer.',
    number_lost: 'This device no longer knows its number. Make a new code on your computer.',
    gone: 'This device is no longer connected.',
    refused: 'The computer did not let this device in. To try again, make a new code there.',
    unreachable:
      'Ocean does not answer. Check that the computer is on, that Ocean runs there, ' +
      'and that Tailscale is on here.',
  };

  const at = (id) => document.getElementById(id);
  const input = at('code');

  // Only one of these is on the page at a time.
  function show(part) {
    for (const id of ['install', 'join', 'number']) at(id).hidden = id !== part;
  }

  function tell(problem) {
    at('problem').textContent = problem || '';
    at('problem').hidden = !problem;
  }

  // Ocean's answer. A refusal has an `error`, and so does no answer at all.
  async function ask(path, options) {
    try {
      const response = await fetch(path, { cache: 'no-store', ...options });
      return await response.json();
    } catch {
      return { error: 'unreachable' };
    }
  }

  const problemOf = ({ error, message }) =>
    error && (TEXTS[error] || message || `Ocean could not do this (${error}).`);

  // The page that sent the person here, if it is one of this Ocean's. The
  // browser's own reading decides: it takes `/\` and `/<tab>/` for `//`.
  function next() {
    const page = new URLSearchParams(location.search).get('next') || '/';
    try {
      const { origin, href } = new URL(page, location.origin);
      if (page.startsWith('/') && origin === location.origin) return href;
    } catch {}
    return '/';
  }

  // `open` is the chat that the code names.
  function enter({ open }) {
    location.replace(open ? `/?${new URLSearchParams({ session: open })}` : next());
  }

  async function wait(number) {
    const big = document.createElement('strong');
    big.textContent = number;
    at('number').replaceChildren('Type ', big, ' on your computer');
    show('number');
    for (;;) {
      const standing = await ask('/v1/devices/self');
      if (standing.state === 'connected') return enter(standing);
      tell(problemOf(standing));
      if (standing.state === 'refused' || standing.state === 'unknown') {
        input.value = '';
        show('join');
        return tell(standing.state === 'refused' ? TEXTS.refused : TEXTS.code_ended);
      }
      await new Promise((resolve) => setTimeout(resolve, 2000));
    }
  }

  at('join').addEventListener('submit', async (event) => {
    event.preventDefault();
    tell();
    at('connect').disabled = true;
    const answer = await ask('/v1/devices/knock', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code: input.value }),
    });
    at('connect').disabled = false;
    if (answer.error) return tell(problemOf(answer));
    // Ocean tells the number only once, and a phone may close the page while it
    // waits. Like the cookie, the number then has to outlive it.
    localStorage.setItem('ocean-connect-number', answer.number);
    wait(answer.number);
  });
  at('here').addEventListener('click', () => show('join'));

  // The code comes after `#`, which no server sees. It must not stay in the
  // address, where a bookmark or a shared link would keep it.
  const linked = location.hash.slice(1);
  history.replaceState(null, '', location.pathname + location.search);
  // A new link in the same tab changes only the part after `#`.
  addEventListener('hashchange', () => location.reload());

  const standing = await ask('/v1/devices/self');
  if (standing.state === 'connected') {
    // A device that is in follows a new link without using its code up.
    const code = linked && new URLSearchParams({ code: linked });
    return enter(code ? await ask(`/v1/devices/self?${code}`) : standing);
  }
  const number = localStorage.getItem('ocean-connect-number');
  if (standing.state === 'waiting' && number) return wait(number);
  // Either answer is about the code that this device has used last. A new code
  // ends both, so one in the link is that old code and of no more use.
  const last = { waiting: TEXTS.number_lost, refused: TEXTS.refused }[standing.state];
  const code = last ? '' : linked;
  // The app sends a device here with `gone` when it was removed.
  const gone = standing.state === 'unknown' && new URLSearchParams(location.search).has('gone');
  input.value = code;
  if (navigator.standalone === false) {
    // On an iPhone or iPad only the Home Screen app gets alerts. It does not
    // share Safari's cookies, so joining here first would be in vain.
    at('steps').textContent =
      'Tap Share, then Add to Home Screen. Open Ocean from there and type ' +
      (code ? `${code}.` : 'the code from your computer.');
    show('install');
  } else {
    show('join');
  }
  tell(last || (gone && TEXTS.gone) || problemOf(standing));
})();
