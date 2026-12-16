const vm = require('vm');

let input = '';
process.stdin.setEncoding('utf8');
process.stdin.on('data', d => { input += d; });
process.stdin.on('end', () => {
  const write = obj => process.stdout.write(JSON.stringify(obj) + '\n');
  try {
    const payload = JSON.parse(input || '{}');
    const fockPath = process.argv[2];
    global.window = globalThis;
    globalThis.location = {
      hostname: 'm.qidian.com',
      host: 'm.qidian.com',
      protocol: 'https:',
      href: 'https://m.qidian.com/',
      origin: 'https://m.qidian.com',
      pathname: '/',
      search: '',
      hash: ''
    };
    try {
      Object.defineProperty(globalThis, 'navigator', {
        value: { userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36' },
        configurable: true
      });
    } catch (e) {}
    const Fock = require(fockPath);
    Fock.initialize();
    Fock.setupUserKey(String(payload.ywguid || ''));
    globalThis.fkp = String(payload.fkp || '');
    vm.runInThisContext(atob(globalThis.fkp), { timeout: 5000 });
    let finished = false;
    const timer = setTimeout(() => {
      if (finished) return;
      finished = true;
      write({ ok: false, error: 'timeout' });
      process.exit(2);
    }, 9000);
    Fock.unlock(String(payload.content || ''), String(payload.chapterId || ''), (code, text) => {
      if (finished) return;
      finished = true;
      clearTimeout(timer);
      write({ ok: Number(code) === 0, code: code, content: text || '' });
      process.exit(Number(code) === 0 ? 0 : 1);
    });
  } catch (e) {
    write({ ok: false, error: String((e && e.message) || e) });
    process.exit(1);
  }
});
