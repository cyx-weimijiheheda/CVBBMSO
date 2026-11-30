const { invoke } = window.__TAURI__.core;
const status = document.querySelector('[role="status"]');
const address = document.querySelector('#accoding-address');
let readingAddress = false;

async function refreshAddress() {
  if (document.hidden || readingAddress) return;
  readingAddress = true;
  try {
    const current = (await invoke('accoding_address')) ?? '';
    if (address.value !== current) address.value = current;
  } catch {
    address.value = '';
  } finally {
    readingAddress = false;
  }
}

for (const button of document.querySelectorAll('[data-navigation]')) {
  button.addEventListener('click', async () => {
    button.disabled = true;
    status.textContent = '';
    try {
      await invoke('navigate_accoding', { action: button.dataset.navigation });
    } catch (error) {
      status.textContent = typeof error === 'string' ? error : '当前页面暂无法执行该操作，请稍后再试。';
    } finally {
      button.disabled = false;
    }
  });
  button.disabled = false;
}

void refreshAddress();
setInterval(refreshAddress, 500);
document.addEventListener('visibilitychange', refreshAddress);
