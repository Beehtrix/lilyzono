// "Check for updates" in the Help menu. The app asks GitHub (desktop/src/main.rs) and shows
// its own notice when there is a newer version; Studio only says how the check ended.
import { t, tf } from './i18n.js';
import { showToast } from './status.js';

const UPDATE_ORIGIN = 'https://lilyzono-update.localhost';

let checking = false;
export const checkingForUpdate = (): boolean => checking;

export async function checkForUpdate(): Promise<void> {
  if (checking) return;
  checking = true;
  showToast(t('dyn.update.checking', 'Đang kiểm tra bản mới…'));
  try {
    let response: Response;
    try {
      response = await fetch(`${UPDATE_ORIGIN}/check`, { method: 'POST' });
    } catch {
      throw new Error(t('dyn.update.noApp', 'Chỉ kiểm tra được trong app Lilyzono cho Windows.'));
    }
    if (!response.ok) throw new Error(tf('dyn.update.failed', 'Không kiểm tra được bản mới: {reason}', { reason: await response.text() }));
    const { current, newer } = await response.json() as { current: string; newer: boolean };
    showToast(newer ? '' : tf('dyn.update.latest', 'Bạn đang dùng bản mới nhất (v{version}).', { version: current }), 6000);
  } catch (error) {
    showToast(error instanceof Error ? error.message : String(error), 10_000);
  } finally {
    checking = false;
  }
}
