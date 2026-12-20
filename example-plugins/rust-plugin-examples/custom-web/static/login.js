let latestAttempt = 0;
document.querySelector('form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const attempt = ++latestAttempt;
  const status = document.querySelector('#status');
  const input = document.querySelector('#password');
  const body = JSON.stringify({password: input.value, label: 'Browser smoke'});
  input.value = '';
  status.textContent = 'Logging in…';
  try {
    const reply = await fetch('/api/login', {
      method: 'POST', headers: {'Content-Type': 'application/json'}, body
    });
    if (!reply.ok) throw new Error();
    const {token} = await reply.json();
    if (typeof token !== 'string' || !token) throw new Error();
    const echo = await fetch('/api/echo/7', {headers: {Authorization: `Bearer ${token}`}});
    if (!echo.ok || await echo.text() !== 'GET:7') throw new Error();
    if (attempt === latestAttempt) status.textContent = 'Logged in';
  } catch {
    if (attempt === latestAttempt) status.textContent = 'Login failed. Try again.';
  }
});
