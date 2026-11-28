import { useEffect, useRef, useState } from 'react';
import { Download, FolderOpen, CheckCircle2, LoaderCircle, XCircle } from 'lucide-react';
import { Modal } from './Modal';
import { useEditorStore } from '../state/editorStore';
import { cancelExport, chooseExportDirectory, getExportProgress, native, onExportProgress, startExport } from '../platform/desktop';
import { syncCurrentAssets } from '../images/syncAssets';
import type { CollageExportSettings, ExportProgress } from '../core/types';
import { PageExportSelection } from './PageExportSelection';
import { exportPageIds, exportStatusLabel, remainingExportPageIds, type ExportScope } from './exportSelection';
import { acceptExportProgress, isExportJobActive } from './exportJobState';
export function ExportDialog({ onClose, onBusyChange }: { onClose(): void; onBusyChange?(value: boolean): void }) {
  const s = useEditorStore();
  const [settings, setSettings] = useState<CollageExportSettings>(() => s.outputSettings.export ?? {
    scope: s.selectedPageIds.length === s.project.pages.length ? 'all' : 'selected',
    format: 'jpg',
    quality: 100,
  });
  const { scope, format, quality } = settings;
  const updateSettings = (patch: Partial<CollageExportSettings>) => {
    const next = { ...settings, ...patch };
    setSettings(next);
    s.updateOutputSettings({ export: next });
  };
  const setScope = (scope: ExportScope) => updateSettings({ scope });
  const setFormat = (format: CollageExportSettings['format']) => updateSettings({ format });
  const setQuality = (quality: number) => updateSettings({ quality });
  const [directory, setDirectory] = useState(''), [starting, setStarting] = useState(false), [error, setError] = useState('');
  const [progressError, setProgressError] = useState('');
  const [progress, setProgress] = useState<ExportProgress | null>(null);
  const startingRef = useRef(false);
  const lastRequest = useRef<{ projectId: string; pageIds: string[] } | null>(null);
  const busy = isExportJobActive(progress, starting);
  useEffect(() => { onBusyChange?.(busy); }, [busy, onBusyChange]);
  const activeJobId = isExportJobActive(progress) ? progress?.jobId : undefined;
  const ids = exportPageIds(s.project, scope, s.activePageId, s.selectedPageIds);
  const hasMultiplePages = s.project.pages.length > 1;
  const remainingIds = lastRequest.current?.projectId === s.project.id
    ? remainingExportPageIds(lastRequest.current.pageIds, progress) : [];
  const hasSeparateRetry = remainingIds.length > 0 &&
    (remainingIds.length !== ids.length || remainingIds.some((id, index) => ids[index] !== id));

  useEffect(() => {
    if (!activeJobId) return;
    let disposed = false, polling = false, unlisten: (() => void) | undefined;
    const accept = (incoming: ExportProgress) => {
      if (!disposed) setProgress(current => acceptExportProgress(current, incoming, activeJobId));
    };
    void onExportProgress(accept).then(stop => { if (disposed) stop(); else unlisten = stop; })
      .catch(() => { /* Status polling also works when event subscription is unavailable. */ });
    const poll = async () => {
      if (polling) return;
      polling = true;
      try {
        const latest = await getExportProgress(activeJobId);
        if (disposed) return;
        setProgressError('');
        if (latest) accept(latest);
        else setProgress(current => current?.jobId === activeJobId && isExportJobActive(current) ? {
          ...current, state: 'failed', savedPageIds: undefined,
          errors: [...current.errors, '找不到本次导出记录，请先检查输出文件夹。'],
        } : current);
      } catch (e) {
        if (!disposed) setProgressError(`暂时无法读取导出进度：${String(e)}`);
      } finally { polling = false; }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), 1500);
    return () => { disposed = true; unlisten?.(); window.clearInterval(timer); };
  }, [activeJobId]);

  const run = async (retryIds?: string[]) => {
    if (busy || startingRef.current) return;
    setError('');
    setProgressError('');
    // Freeze the requested project and pages before asynchronous file selection
    // or source synchronisation, so navigation cannot change the export target.
    const snapshot = useEditorStore.getState(), projectId = snapshot.project.id;
    const requestedIds = retryIds ?? exportPageIds(snapshot.project, scope, snapshot.activePageId, snapshot.selectedPageIds);
    if (!requestedIds.length) { setError(snapshot.project.pages.length ? '请至少勾选一页，或选择导出全部页面。' : '项目还没有页面，请先新增页面。'); return; }
    if (!native) { setError('原图导出需要在 macOS 桌面应用中进行。浏览器预览不会用低清代理图代替原图导出。'); return; }
    startingRef.current = true;
    setStarting(true);
    try {
      const folder = directory || await chooseExportDirectory(); if (!folder) return;
      setDirectory(folder);
      await syncCurrentAssets(requestedIds);
      const current = useEditorStore.getState();
      if (current.project.id !== projectId) throw new Error('项目已切换，请重新开始导出。');
      const latestProject = current.project;
      const availableIds = new Set(latestProject.pages.map(page => page.id));
      if (requestedIds.some(id => !availableIds.has(id))) throw new Error('待导出的页面已删除，请重新选择。');
      const jobId = await startExport(latestProject, { pageIds: requestedIds, format, quality, directory: folder, prefix: latestProject.name });
      lastRequest.current = { projectId, pageIds: requestedIds };
      setProgress({ jobId, completed: 0, total: requestedIds.length, pageName: '', state: 'running', errors: [], paths: [] });
    } catch (e) { setError(String(e)); }
    finally { startingRef.current = false; setStarting(false); }
  };
  const cancel = async () => {
    if (!progress || !activeJobId) return;
    setProgress(current => current?.state === 'running' ? { ...current, state: 'cancelling' } : current);
    try { await cancelExport(activeJobId); }
    catch (e) {
      setError(String(e));
      setProgress(current => current?.jobId === activeJobId && current.state === 'cancelling' ? { ...current, state: 'running' } : current);
    }
  };
  const close = () => { if (!busy && !startingRef.current) onClose(); };
  return <Modal title="导出作品" onClose={close} className="export-modal"><div className="modal-body">
    <div className="export-summary"><div className="export-icon"><Download size={24} /></div><div><b>{s.project.name}</b><p>每页 {s.project.document.width} × {s.project.document.height} px · sRGB</p></div></div>
    <fieldset disabled={busy}>{hasMultiplePages && <><label className="form-label">导出范围</label><div className="scope-options">{([['all','全部页面',s.project.pages.length],['selected','所选页面',s.selectedPageIds.length],['current','当前页面',1]] as const).map(([value,label,count]) => <button key={value} className={scope === value ? 'selected' : ''} aria-pressed={scope === value} onClick={() => setScope(value)}><span>{label}</span><b>{count} 页</b></button>)}</div>
      <section className="export-page-selection" aria-label="选择待导出的页面">
        <div className="export-page-selection-header"><b>勾选页面</b><span>已勾选 {s.selectedPageIds.length} / {s.project.pages.length} 页</span>
          <button onClick={() => { s.setSelectedPageIds(s.project.pages.map(page => page.id)); setScope('selected'); }}>全选</button>
          <button onClick={() => { s.setSelectedPageIds([]); setScope('selected'); }}>清空</button>
        </div>
        <div className="export-page-selection-list">{s.project.pages.map((page, index) => <div className="export-page-selection-row" key={page.id}>
          <PageExportSelection pageId={page.id} disabled={busy} onSelectionChange={() => setScope('selected')} />
          <span>{String(index + 1).padStart(2, '0')} · {page.name}</span>{page.id === s.activePageId && <small>当前</small>}
        </div>)}</div>
      </section>
      {scope === 'selected' && !ids.length && <p className="export-empty-selection" role="status">还未勾选页面。请在列表或同屏页头勾选要导出的页面。</p>}
      </>}
      {!s.project.pages.length && <p className="export-empty-selection" role="status">项目还没有页面，请先新增页面。</p>}
      <div className="export-format-row"><label className="form-label">文件格式<select value={format} onChange={e => setFormat(e.target.value as 'jpg'|'png')}><option value="jpg">JPG · 摄影分享</option><option value="png">PNG · 无损编码</option></select></label><label className="form-label">图像质量<select disabled={format === 'png'} value={quality} onChange={e => setQuality(+e.target.value)}>{[100,95,90,80].map(n => <option key={n} value={n}>{n}{n === 100 ? ' · 最高' : ''}</option>)}</select></label></div>
      <label className="form-label">保存位置<button className="directory-button" onClick={async () => { if (!native) { setError('请在桌面应用中选择导出位置。'); return; } try { const path = await chooseExportDirectory(); if (path) setDirectory(path); } catch (e) { setError(String(e)); } }}><FolderOpen size={16} /><span>{directory || '选择导出文件夹…'}</span></button></label>
    </fieldset>
    {progress && <section className={`export-progress ${progress.state}`} aria-label="导出进度" aria-live="polite">
      <div>{activeJobId ? <LoaderCircle className="spin" size={17} /> : progress.state === 'completed' && !progress.errors.length ? <CheckCircle2 size={17} /> : <XCircle size={17} />}
        <b>{exportStatusLabel(progress)}</b><span>已保存 {progress.paths.length} / {progress.total} 页</span></div>
      {activeJobId && <><progress aria-label="已处理页数" max={progress.total || 1} value={progress.completed} /><p>{progress.pageName}</p></>}
      {progress.errors.length > 0 && <div className="export-errors">{progress.errors.map((message, i) => <p key={i}>{message}</p>)}</div>}
      {hasSeparateRetry && <button className="quiet-button" disabled={busy} onClick={() => void run(remainingIds)}>只重试未导出的 {remainingIds.length} 页</button>}
    </section>}
    {activeJobId && progressError && <p className="form-error">{progressError}</p>}
    {error && <p className="form-error">{error}</p>}<p className="form-note">从原始照片重新渲染。相同文件名自动区分，原图不会被修改。</p>
  </div><footer>{busy
    ? <button className="quiet-button" disabled={!activeJobId || progress?.state === 'cancelling'} onClick={() => void cancel()}>取消导出</button>
    : <button className="quiet-button" onClick={close}>{progress ? '关闭' : '取消'}</button>}
    <button className="primary-button" disabled={busy || !ids.length} onClick={() => void run()}><Download size={15} />{busy ? '导出中…' : `导出 ${ids.length} 页`}</button>
  </footer></Modal>;
}
