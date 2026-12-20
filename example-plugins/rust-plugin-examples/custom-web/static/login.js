const input = document.querySelector('#password');
const button = document.querySelector('button');
const statusMessage = document.querySelector('#status');
let latestAttempt = 0;
let retryToken;
document.querySelector('form').addEventListener('submit', async (event) => {
  event.preventDefault();
  if (button.disabled) return;
  const attempt = ++latestAttempt;
  let token = retryToken;
  if (!token) {
    const body = JSON.stringify({password: input.value, label: 'Browser smoke'});
    input.value = '';
    statusMessage.textContent = 'Logging in…';
    try {
      const reply = await fetch('/api/login', {
        method: 'POST', headers: {'Content-Type': 'application/json'}, body
      });
      if (!reply.ok) throw new Error();
      token = (await reply.json()).token;
      if (typeof token !== 'string' || !token) throw new Error();
    } catch {
      if (attempt === latestAttempt) statusMessage.textContent = 'Login failed. Try again.';
      return;
    }
    if (attempt !== latestAttempt) return;
  }

  input.disabled = true;
  button.disabled = true;
  statusMessage.textContent = 'Checking site access…';
  try {
    const echo = await fetch('/api/echo/7', {headers: {Authorization: `Bearer ${token}`}});
    if (echo.status === 401) {
      statusMessage.textContent = 'Session expired. Log in again.';
    } else {
      if (!echo.ok || await echo.text() !== 'GET:7') throw new Error();
      statusMessage.textContent = 'Logged in';
    }
    retryToken = undefined;
    input.disabled = false;
    button.textContent = 'Log in';
  } catch {
    retryToken = token;
    button.textContent = 'Retry request';
    statusMessage.textContent = 'Signed in, but the site is unavailable.';
  } finally {
    button.disabled = false;
  }
});
