// a16: MetadataDiff 纯 Mode、纯 Rename 与同 blob 复合改名+chmod 且无伪 Patch（P1-07）

import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { setIpcTransportAdapter, type DiffResponse } from '$lib/ipc';
import * as DiffViewerModule from '../../src/components/diff-viewer/DiffViewer.svelte';
import MetadataDiff from '../../src/components/diff-viewer/MetadataDiff.svelte';
import * as MetadataDiffModule from '../../src/components/diff-viewer/MetadataDiff.svelte';
import {
  makeImageDiffResponse,
  readModuleExport,
  type MetadataChangeDescription,
} from './a-shared';

const isCompoundPureMetadataDiff = readModuleExport<(diff: DiffResponse) => boolean>(
  DiffViewerModule,
  'isCompoundPureMetadataDiff',
);
const formatGitModeLabel = readModuleExport<(mode: string | null) => string>(
  MetadataDiffModule,
  'formatGitModeLabel',
);
const describeMetadataChange = readModuleExport<
  (diff: DiffResponse) => MetadataChangeDescription
>(MetadataDiffModule, 'describeMetadataChange');

describe('a16 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a16: verifies MetadataDiff ModeOnly, RenameOnly, and compound rename+chmod cards with zero fake text hunks', () => {
    expect(formatGitModeLabel('100644')).toBe('100644（普通文件）');
    expect(formatGitModeLabel('100755')).toBe('100755（可执行文件）');

    const modeOnlyDiff: DiffResponse = {
      ...makeImageDiffResponse(),
      repoPath: 'scripts/deploy.sh',
      displayPath: 'scripts/deploy.sh',
      kind: 'ModeOnly',
      oldMode: '100644',
      newMode: '100755',
      oldPath: 'scripts/deploy.sh',
      newPath: 'scripts/deploy.sh',
      imageDiff: null,
    };
    const modeDesc = describeMetadataChange(modeOnlyDiff);
    expect(modeDesc.hasModeChange).toBe(true);
    expect(modeDesc.hasContentChange).toBe(false);
    expect(modeDesc.contentIdentical).toBe(true);
    const modeHtml = render(MetadataDiff, { props: { diff: modeOnlyDiff } }).body;
    expect(modeHtml).toContain('data-metadata-kind="ModeOnly"');
    expect(modeHtml).toContain('100644（普通文件）');
    expect(modeHtml).toContain('100755（可执行文件）');
    expect(modeHtml).not.toContain('@@ -');

    const renameOnlyDiff: DiffResponse = {
      ...makeImageDiffResponse(),
      repoPath: 'docs/renamed.md',
      displayPath: 'docs/renamed.md',
      kind: 'RenameOnly',
      oldMode: '100644',
      newMode: '100644',
      oldPath: 'docs/original.md',
      newPath: 'docs/renamed.md',
      imageDiff: null,
    };
    const renameDesc = describeMetadataChange(renameOnlyDiff);
    expect(renameDesc.hasPathChange).toBe(true);
    expect(renameDesc.hasContentChange).toBe(false);
    const renameHtml = render(MetadataDiff, { props: { diff: renameOnlyDiff } }).body;
    expect(renameHtml).toContain('data-metadata-kind="RenameOnly"');
    expect(renameHtml).toContain('100% 相同内容');
    expect(renameHtml).not.toContain('@@ -');

    // P1-07：同 blob 同时改名 + chmod 复合纯元数据展示
    const compoundDiff: DiffResponse = {
      ...makeImageDiffResponse(),
      repoPath: 'scripts/deploy-v2.sh',
      displayPath: 'scripts/deploy-v2.sh',
      kind: 'RenameOnly',
      oldMode: '100644',
      newMode: '100755',
      oldPath: 'scripts/deploy-v1.sh',
      newPath: 'scripts/deploy-v2.sh',
      imageDiff: null,
    };
    expect(isCompoundPureMetadataDiff(compoundDiff)).toBe(true);
    const compoundDesc = describeMetadataChange(compoundDiff);
    expect(compoundDesc.isCompoundMetadata).toBe(true);
    expect(compoundDesc.hasPathChange).toBe(true);
    expect(compoundDesc.hasModeChange).toBe(true);
    expect(compoundDesc.contentIdentical).toBe(true);

    const compoundHtml = render(MetadataDiff, { props: { diff: compoundDiff } }).body;
    expect(compoundHtml).toContain('data-metadata-compound="true"');
    expect(compoundHtml).toContain('data-testid="metadata-diff-scroll"');
    expect(compoundHtml).toContain('scripts/deploy-v1.sh');
    expect(compoundHtml).toContain('scripts/deploy-v2.sh');
    expect(compoundHtml).toContain('100644（普通文件）');
    expect(compoundHtml).toContain('100755（可执行文件）');
    expect(compoundHtml).not.toContain('@@ -');
  });
});
