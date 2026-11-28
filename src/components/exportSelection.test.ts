import { describe, expect, it } from 'vitest';
import { createPage, createProject } from '../core/templates';
import type { ExportProgress } from '../core/types';
import { exportPageIds, exportStatusLabel, remainingExportPageIds } from './exportSelection';

describe('export page selection', () => {
  const project = createProject({ canvasSizing: 'fixed' });
  project.pages.push(createPage('split-y', project.templates, project.document), createPage('split-y', project.templates, project.document));
  const ids = project.pages.map(page => page.id);

  it('exports only the checked pages in document order and never substitutes the active page', () => {
    expect(exportPageIds(project, 'selected', ids[1], [ids[2], 'deleted', ids[0], ids[2]])).toEqual([ids[0], ids[2]]);
    expect(exportPageIds(project, 'selected', ids[1], [])).toEqual([]);
  });

  it('keeps current/all scopes distinct from export checks and excludes a deleted current page', () => {
    expect(exportPageIds(project, 'current', ids[1], [ids[0], ids[2]])).toEqual([ids[1]]);
    expect(exportPageIds(project, 'all', ids[1], [])).toEqual(ids);
    expect(exportPageIds(project, 'current', 'deleted', ids)).toEqual([]);
  });

  it('captures a fresh list whose target cannot change while an export awaits file selection', () => {
    const selected = [ids[0], ids[2]], frozen = exportPageIds(project, 'selected', ids[1], selected);
    selected.splice(0, selected.length, ids[1]);
    expect(frozen).toEqual([ids[0], ids[2]]);
    expect(exportPageIds(project, 'selected', ids[1], selected)).toEqual([ids[1]]);
  });

  it('exports the sole page without requiring checks or an active page for any scope', () => {
    const onePage = { pages: [project.pages[1]] };
    for (const scope of ['selected', 'all', 'current'] as const) {
      expect(exportPageIds(onePage, scope, 'deleted', [])).toEqual([ids[1]]);
      expect(exportPageIds(onePage, scope, ids[0], [ids[0]])).toEqual([ids[1]]);
    }
  });

  it('does not produce an export target for an empty project in any scope', () => {
    for (const scope of ['selected', 'all', 'current'] as const) {
      expect(exportPageIds({ pages: [] }, scope, ids[0], ids)).toEqual([]);
    }
  });

  it('preserves every selection of four pages, including an empty selection, in document order', () => {
    const fourPages = { pages: [...project.pages, createPage('split-y', project.templates, project.document)] };
    const allIds = fourPages.pages.map(page => page.id);
    for (let mask = 0; mask < 16; mask++) {
      const selected = allIds.filter((_, index) => (mask & (1 << index)) !== 0);
      expect(exportPageIds(fourPages, 'selected', allIds[2], [...selected].reverse())).toEqual(selected);
    }
  });

  it('includes pages beyond the ten-page workspace up to the project limit', () => {
    const large = { pages: Array.from({ length: 1000 }, (_, index) => ({ ...project.pages[0], id: String(index + 1) })) };
    const allIds = large.pages.map(page => page.id);
    expect(exportPageIds(large, 'all', '999', [])).toEqual(allIds);
    expect(exportPageIds(large, 'current', '1000', [])).toEqual(['1000']);
    expect(exportPageIds(large, 'selected', '999', ['1000', '20', '1', '500'])).toEqual(['1', '20', '500', '1000']);
  });

  it('recomputes the single-page exception when pages are added or removed without falling back in a multi-page project', () => {
    const changing = { pages: [project.pages[0]] };
    expect(exportPageIds(changing, 'selected', ids[0], [])).toEqual([ids[0]]);
    changing.pages.push(project.pages[1]);
    expect(exportPageIds(changing, 'selected', ids[0], [])).toEqual([]);
    expect(exportPageIds(changing, 'current', ids[1], [])).toEqual([ids[1]]);
    expect(exportPageIds(changing, 'all', ids[0], [])).toEqual([ids[0], ids[1]]);
    changing.pages.splice(0, 1);
    expect(exportPageIds(changing, 'selected', ids[0], [])).toEqual([ids[1]]);
  });
});

describe('collage export results', () => {
  const ids = ['first', 'second', 'third', 'fourth'];
  const partial: ExportProgress = {
    jobId: 'test', completed: 4, total: 4, pageName: 'fourth', state: 'completed', errors: ['error', 'error'],
    paths: ['a.jpg', 'c.jpg'], savedPageIds: ['first', 'third'],
  };

  it('distinguishes four processed pages from four saved files', () => {
    expect(exportStatusLabel(partial)).toBe('部分页面未导出');
    expect(exportStatusLabel({ ...partial, state: 'failed' })).toBe('部分页面未导出');
    expect(exportStatusLabel({ ...partial, state: 'failed', paths: [], savedPageIds: [] })).toBe('导出未完成');
    expect(exportStatusLabel({ ...partial, paths: ids, errors: [] })).toBe('导出完成');
  });

  it('retries by original page IDs across failures, collisions and cancellation, including pages not reached', () => {
    expect(remainingExportPageIds(ids, partial)).toEqual(['second', 'fourth']);
    const cancelled = { ...partial, completed: 1, state: 'cancelled' as const, savedPageIds: ['first'], paths: ['export-01-2.jpg'] };
    expect(remainingExportPageIds(ids, cancelled)).toEqual(ids.slice(1));
    expect(remainingExportPageIds(ids, { ...partial, paths: [], savedPageIds: [], state: 'failed' })).toEqual(ids);
    expect(remainingExportPageIds(ids, { ...partial, paths: ids, savedPageIds: ids, errors: [] })).toEqual([]);
  });

  it('only offers exact retry when the job is terminal and its saved pages can be identified', () => {
    expect(remainingExportPageIds(ids, null)).toEqual([]);
    expect(remainingExportPageIds(ids, { ...partial, savedPageIds: undefined })).toEqual([]);
    expect(remainingExportPageIds(ids, { ...partial, savedPageIds: ['first'] })).toEqual([]);
    expect(remainingExportPageIds(ids, { ...partial, state: 'running' })).toEqual([]);
    expect(remainingExportPageIds(ids, { ...partial, state: 'cancelling' })).toEqual([]);
  });
});
