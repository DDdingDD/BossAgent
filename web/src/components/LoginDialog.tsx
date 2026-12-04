// 登录 BOSS 直聘对话框（PRD F-02-01、AC-02-11）：桌面端默认应用内扫码，保留外部 Chrome 备用路径。
// 登录成功由后端自动检测（没有「已登录」按钮）；进度与结果看任务面板，10 分钟超时由后端兜底。

import { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { LoaderCircle, UserRoundCheck } from 'lucide-react';
import { ApiError, api, errorMessage } from '../api';
import { startErrorKey } from '../collection/configForm';
import { isDesktop } from '../theme';
import type { LoginStateView } from '../types';
import { Modal } from './Modal';

interface LoginDialogProps {
  projectId: number;
  /** 当前方向的登录状态：提示已绑定账号与运行中的 Chrome。 */
  loginState: LoginStateView | null;
  onClose: () => void;
  /** 任务已受理；任务面板会自动展开。 */
  onStarted: () => void;
}

const BUTTON = 'inline-flex items-center gap-1 rounded-md border border-border bg-raised px-3 py-1.5 text-sm text-ink-2 hover:bg-hover hover:text-ink disabled:cursor-default disabled:opacity-50';
const PRIMARY = 'inline-flex items-center gap-1 rounded-md bg-accent px-3 py-1.5 text-sm font-medium text-white hover:bg-accent-hover disabled:cursor-default disabled:opacity-50';

export function LoginDialog({ projectId, loginState, onClose, onStarted }: LoginDialogProps) {
  const { t } = useTranslation();
  const [starting, setStarting] = useState(false);
  const [failure, setFailure] = useState<{ code: string; message: string } | null>(null);

  const desktop = isDesktop();
  const start = async (mode: 'in_app' | 'chrome') => {
    if (starting) return;
    setStarting(true);
    setFailure(null);
    try {
      if (mode === 'in_app') {
        await window.bossagentDesktop!.startBossLogin(projectId);
      } else {
        await api.tasks.startLogin(projectId);
      }
      onStarted();
    } catch (e) {
      setFailure({ code: e instanceof ApiError ? e.code : '', message: errorMessage(e) });
    } finally {
      setStarting(false);
    }
  };

  const status = loginState?.status ?? null;
  const browser = loginState?.browser ?? null;
  const failureKey = failure ? startErrorKey(failure.code) : null;
  const failureText = failure ? (failureKey ? t(failureKey, { message: failure.message }) : failure.message) : null;

  return (
    <Modal
      title={t('login.title')}
      onClose={onClose}
      footer={
        <div className="flex items-center justify-end gap-2">
          <button type="button" onClick={onClose} className={BUTTON}>
            {t('common.cancel')}
          </button>
          {desktop ? (
            <button type="button" disabled={starting} onClick={() => void start('chrome')} className={BUTTON}>
              {t('login.chromeFallback')}
            </button>
          ) : null}
          <button type="button" disabled={starting} onClick={() => void start(desktop ? 'in_app' : 'chrome')} className={PRIMARY} autoFocus>
            {starting ? <LoaderCircle className="h-4 w-4 animate-spin" /> : <UserRoundCheck className="h-4 w-4" />}
            {starting ? t('common.loading') : t(desktop ? 'login.startInApp' : 'login.startChrome')}
          </button>
        </div>
      }
    >
      <p className="text-sm leading-6 text-ink-2">{t(desktop ? 'login.introInApp' : 'login.introChrome')}</p>
      <ol className="mt-3 list-decimal space-y-1.5 pl-5 text-sm leading-6 text-ink-2">
        <li>{t('login.steps.scan')}</li>
        <li>{t('login.steps.detect')}</li>
        <li>{t('login.steps.timeout')}</li>
      </ol>
      {loginState?.account_bound ? (
        <div className="mt-4 rounded-md border border-warn/40 bg-warn-soft px-3 py-2 text-sm leading-6 text-warn">{t('login.bound', { id: loginState.account_id ?? '?' })}</div>
      ) : (
        <div className="mt-4 rounded-md border border-border bg-canvas px-3 py-2 text-sm leading-6 text-ink-3">{t('login.unbound')}</div>
      )}
      <dl className="mt-4 grid gap-x-6 gap-y-2 text-sm sm:grid-cols-2">
        <div className="flex items-center gap-2">
          <dt className="shrink-0 text-ink-3">{t('login.current')}</dt>
          <dd>{status ? t(`settings.login.status.${status}`, { defaultValue: status }) : '-'}</dd>
        </div>
        <div className="flex items-center gap-2">
          <dt className="shrink-0 text-ink-3">Chrome</dt>
          <dd className="text-ink-2">{browser?.running ? t('login.browserRunning', { port: browser.port }) : t('settings.login.browserNone')}</dd>
        </div>
      </dl>
      {failureText ? <div className="mt-3 rounded-md border border-bad/40 bg-bad-soft px-3 py-2 text-sm text-bad">{failureText}</div> : null}
    </Modal>
  );
}
