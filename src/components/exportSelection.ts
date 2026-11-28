import type { ExportProgress, ExportScope, Project } from '../core/types';
import { isExportJobActive } from './exportJobState';

export type { ExportScope } from '../core/types';

/** A one-page project needs no selection; multi-page projects use the explicit scope. */
export function exportPageIds(project: Pick<Project, 'pages'>, scope: ExportScope, activePageId: string, selectedPageIds: string[]): string[] {
  if (project.pages.length === 1) return [project.pages[0].id];
  const wanted = new Set(scope === 'current' ? [activePageId] : selectedPageIds);
  return project.pages.filter(page => scope === 'all' || wanted.has(page.id)).map(page => page.id);
}

/** Retry only pages the previous job did not commit, including unattempted pages after cancellation. */
export function remainingExportPageIds(requestedIds: string[], progress: ExportProgress | null): string[] {
  if (!progress || isExportJobActive(progress) || !progress.savedPageIds ||
      progress.savedPageIds.length !== progress.paths.length) return [];
  const saved = new Set(progress.savedPageIds);
  return requestedIds.filter(id => !saved.has(id));
}

export function exportStatusLabel(progress: ExportProgress): string {
  if (progress.state === 'cancelled') return '导出已取消';
  if (progress.state === 'cancelling') return '正在取消…';
  if (progress.state === 'running') return `正在处理 ${progress.completed} / ${progress.total} 页`;
  if (progress.state === 'completed' && progress.paths.length === progress.total && !progress.errors.length) return '导出完成';
  return progress.paths.length ? '部分页面未导出' : '导出未完成';
}
