import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type IpcTransportAdapter,
} from '../../src/lib/ipc';
import {
  HUNK_ACTIONS,
  IGNORE_RULE_MODES,
  DISCARD_FILE_OUTCOME_KINDS,
  DISCARD_TARGET_KINDS,
  repoAppendGitignore,
  repoApplyHunk,
  repoDiscardFiles,
  repoPrepareDiscardFiles,
  validateAppendGitignoreRequest,
  validateApplyHunkRequest,
  validateDiscardFilesRequest,
  validatePrepareDiscardFilesRequest,
  type ApplyHunkRequest,
  type DiscardExpectedTarget,
  type DiscardFilesRequest,
  type PrepareDiscardFilesRequest,
  type PrepareDiscardFilesResponse,
  type AppendGitignoreRequest,
} from '../../src/lib/ipc_m12';

const FIXTURE_PATH = path.resolve(
  __dirname,
  '../fixtures/contracts/ipc-commands.json',
);

afterEach(() => {
  setIpcTransportAdapter(null);
});

describe('12B.1 M1.2 Wave 2A IPC Contract & Frontend Wrappers', () => {
  it('aligns Wave 2A commands across ipc-commands.json, protocol.ts and ipc_m12.ts', () => {
    const raw = JSON.parse(fs.readFileSync(FIXTURE_PATH, 'utf8')) as {
      version: string;
      commands: Array<{
        name: string;
        implementedInWave: string;
        argKeys: string[];
      }>;
    };

    expect(raw.commands).toHaveLength(66);
    const byName = new Map(raw.commands.map((c) => [c.name, c]));

    expect(IPC_COMMANDS.REPO_APPLY_HUNK).toBe('repo_apply_hunk');
    expect(IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES).toBe(
      'repo_prepare_discard_files',
    );
    expect(IPC_COMMANDS.REPO_DISCARD_FILES).toBe('repo_discard_files');
    expect(IPC_COMMANDS.REPO_APPEND_GITIGNORE).toBe('repo_append_gitignore');

    expect(byName.get('repo_apply_hunk')).toEqual({
      name: 'repo_apply_hunk',
      implementedInWave: '12B.2',
      argKeys: ['request'],
    });
    expect(byName.get('repo_prepare_discard_files')).toEqual({
      name: 'repo_prepare_discard_files',
      implementedInWave: '12A.2',
      argKeys: ['request'],
    });
    expect(byName.get('repo_discard_files')).toEqual({
      name: 'repo_discard_files',
      implementedInWave: '12A.2',
      argKeys: ['request'],
    });
    expect(byName.get('repo_append_gitignore')).toEqual({
      name: 'repo_append_gitignore',
      implementedInWave: '12A.2',
      argKeys: ['request'],
    });

    expect(HUNK_ACTIONS).toEqual(['Stage', 'Unstage', 'Discard']);
    expect(IGNORE_RULE_MODES).toEqual(['ExactPath', 'Extension', 'Directory']);
    expect(DISCARD_FILE_OUTCOME_KINDS).toEqual([
      'RestoredTracked',
      'TrashedUntracked',
    ]);
    expect(DISCARD_TARGET_KINDS).toEqual([
      'RegularFile',
      'Symlink',
      'Directory',
      'Missing',
    ]);
  });

  it('enforces basis/action constraints, ignoreWhitespace guard and path safety for ApplyHunkRequest', () => {
    const valid: ApplyHunkRequest = {
      repoId: 'repo-1',
      repoPath: 'src/app.ts',
      basis: 'Unstaged',
      action: 'Stage',
      hunkIndex: 0,
      hunkId: 'hunk-0',
      sourceFingerprint: 'sha256:0123456789abcdef',
      ignoreWhitespace: false,
      operationId: 'op-hunk-1',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };

    expect(validateApplyHunkRequest(valid).ok).toBe(true);
    expect(validateApplyHunkRequest({ ...valid, action: 'Discard' }).ok).toBe(
      true,
    );
    expect(
      validateApplyHunkRequest({
        ...valid,
        basis: 'Staged',
        action: 'Unstage',
      }).ok,
    ).toBe(true);

    // 非法基准 + 动作组合必须拒绝
    for (const [basis, action] of [
      ['Unstaged', 'Unstage'],
      ['Staged', 'Stage'],
      ['Staged', 'Discard'],
      ['Commit', 'Stage'],
      ['Commit', 'Unstage'],
      ['Commit', 'Discard'],
    ] as const) {
      expect(validateApplyHunkRequest({ ...valid, basis, action }).ok).toBe(
        false,
      );
    }

    // 忽略空白开启时必须拒绝
    expect(
      validateApplyHunkRequest({ ...valid, ignoreWhitespace: true }).ok,
    ).toBe(false);

    // hunkId 与 hunkIndex 不一致必须拒绝
    expect(
      validateApplyHunkRequest({ ...valid, hunkIndex: 2, hunkId: 'hunk-0' }).ok,
    ).toBe(false);

    // 路径穿越、绝对路径、.git、NUL 与 P2-03 gitraw 编码解码后反例必须拒绝
    for (const badPath of [
      '',
      '/etc/passwd',
      '../escape.txt',
      'a/../../escape.txt',
      '.git/config',
      'bad\0path.txt',
      'gitraw:00',
      'gitraw:2e2e2f78',
      'gitraw:2f6574632f706173737764',
      'gitraw:2e6769742f636f6e666967',
      'gitraw:lit:../x',
      'gitraw:lit:/etc/passwd',
      'gitraw:lit:.git/config',
      'gitraw:lit:a/../../b',
    ]) {
      expect(validateApplyHunkRequest({ ...valid, repoPath: badPath }).ok).toBe(
        false,
      );
    }
  });

  it('validates DiscardFilesRequest and AppendGitignoreRequest and dispatches exact wire payloads', async () => {
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const mockAdapter: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push({ command, args });
        return { ok: true } as T;
      },
    };
    setIpcTransportAdapter(mockAdapter);

    const hunkReq: ApplyHunkRequest = {
      repoId: 'repo-1',
      repoPath: 'src/a.txt',
      basis: 'Unstaged',
      action: 'Stage',
      hunkIndex: 0,
      hunkId: 'hunk-0',
      sourceFingerprint: 'sha256:abcd',
      ignoreWhitespace: false,
      operationId: 'op-1',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    await repoApplyHunk(hunkReq);

    const sha = `sha256:${'a'.repeat(64)}`;
    const prepTok = 'prep-0123456789abcdef0123456789abcdef-1-1';
    const discardReq: DiscardFilesRequest = {
      repoId: 'repo-1',
      paths: ['src/a.txt', 'tmp/new.log'],
      expectedTargets: [
        {
          repoPath: 'src/a.txt',
          kind: 'RegularFile',
          contentSha256: sha,
          byteLen: 12,
          identityToken: '1:0:101',
          preparationToken: prepTok,
        },
        {
          repoPath: 'tmp/new.log',
          kind: 'RegularFile',
          contentSha256: sha,
          byteLen: 8,
          identityToken: '1:0:102',
          preparationToken: prepTok,
        },
      ],
      operationId: 'op-2',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(validateDiscardFilesRequest(discardReq).ok).toBe(true);
    expect(
      validateDiscardFilesRequest({ ...discardReq, paths: [] }).ok,
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({ ...discardReq, paths: ['../outside'] }).ok,
    ).toBe(false);
    await repoDiscardFiles(discardReq);

    const ignoreReq: AppendGitignoreRequest = {
      repoId: 'repo-1',
      repoPath: 'logs/app.log',
      mode: 'Directory',
      expectedIsDirectory: false,
      expectedRule: '/logs/',
      operationId: 'op-3',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    expect(validateAppendGitignoreRequest(ignoreReq).ok).toBe(true);
    expect(
      validateAppendGitignoreRequest({ ...ignoreReq, repoPath: '.git/HEAD' })
        .ok,
    ).toBe(false);
    await repoAppendGitignore(ignoreReq);

    expect(calls).toEqual([
      { command: 'repo_apply_hunk', args: { request: hunkReq } },
      { command: 'repo_discard_files', args: { request: discardReq } },
      { command: 'repo_append_gitignore', args: { request: ignoreReq } },
    ]);

    // 校验失败时绝不触达底层 IPC 传输
    const countBefore = calls.length;
    await expect(
      repoApplyHunk({ ...hunkReq, ignoreWhitespace: true }),
    ).rejects.toMatchObject({ code: 'InvalidInput' });
    expect(calls).toHaveLength(countBefore);
  });

  it('enforces required P0-04 expectedTargets, P1-05 overlapping path guard, P1-08 required gitignore bindings and P2-03 gitraw parity', () => {
    const sha = `sha256:${'a'.repeat(64)}`;
    const prepTok = 'prep-0123456789abcdef0123456789abcdef-1-2';
    const expectedTargets: DiscardExpectedTarget[] = [
      {
        repoPath: 'src/a.txt',
        kind: 'RegularFile',
        contentSha256: sha,
        byteLen: 16,
        identityToken: '1:0:99',
        preparationToken: prepTok,
      },
      {
        repoPath: 'tmp_dir',
        kind: 'Directory',
        contentSha256: sha,
        identityToken: '1:0:100',
        directoryEntries: ['tmp_dir/item.txt'],
        preparationToken: prepTok,
      },
    ];

    const discardWithExpected: DiscardFilesRequest = {
      repoId: 'repo-1',
      paths: ['src/a.txt', 'tmp_dir'],
      expectedTargets,
      operationId: 'op-exp',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(validateDiscardFilesRequest(discardWithExpected).ok).toBe(true);

    // P0-04：省略或传 null 的 expectedTargets 一律拒绝（禁止退回不安全旧路径）
    expect(
      validateDiscardFilesRequest({
        repoId: 'repo-1',
        paths: ['src/a.txt'],
        operationId: 'op-omit-exp',
        expectedStateVersion: 1,
        expectedIndexVersion: 1,
      }).ok,
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({
        repoId: 'repo-1',
        paths: ['src/a.txt'],
        expectedTargets: null,
        operationId: 'op-null-exp',
        expectedStateVersion: 1,
        expectedIndexVersion: 1,
      }).ok,
    ).toBe(false);

    // P0-04：省略 identityToken、byteLen、directoryEntries 或目录成员为空数组均拒绝
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        expectedTargets: [
          {
            repoPath: 'src/a.txt',
            kind: 'RegularFile',
            contentSha256: sha,
            byteLen: 16,
          },
          expectedTargets[1],
        ],
      }).ok,
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        expectedTargets: [
          {
            repoPath: 'src/a.txt',
            kind: 'RegularFile',
            contentSha256: sha,
            identityToken: '1:0:99',
          },
          expectedTargets[1],
        ],
      }).ok,
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        expectedTargets: [
          expectedTargets[0],
          {
            repoPath: 'tmp_dir',
            kind: 'Directory',
            contentSha256: sha,
            identityToken: '1:0:100',
          },
        ],
      }).ok,
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        expectedTargets: [
          expectedTargets[0],
          {
            repoPath: 'tmp_dir',
            kind: 'Directory',
            contentSha256: sha,
            identityToken: '1:0:100',
            directoryEntries: [],
          },
        ],
      }).ok,
    ).toBe(false);

    // P1-05：重叠父子路径必须被前端拒绝
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        paths: ['dir', 'dir/a.txt'],
        expectedTargets: [
          {
            repoPath: 'dir',
            kind: 'Directory',
            contentSha256: sha,
            identityToken: '1:0:10',
            directoryEntries: ['dir/a.txt'],
            preparationToken: prepTok,
          },
          {
            repoPath: 'dir/a.txt',
            kind: 'RegularFile',
            contentSha256: sha,
            byteLen: 4,
            identityToken: '1:0:11',
            preparationToken: prepTok,
          },
        ],
      }).ok,
    ).toBe(false);

    // P0-04：expectedTargets 未覆盖全部 paths 或目录条目逃出目录时拒绝
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        expectedTargets: [expectedTargets[0]],
      }).ok,
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({
        ...discardWithExpected,
        expectedTargets: [
          expectedTargets[0],
          {
            ...expectedTargets[1],
            directoryEntries: ['other/item.txt'],
          },
        ],
      }).ok,
    ).toBe(false);

    // P1-08：expectedIsDirectory 与 expectedRule 必填，省略或 null 一律拒绝；目录+Extension 或含换行预期规则拒绝
    const ignoreWithBindings: AppendGitignoreRequest = {
      repoId: 'repo-1',
      repoPath: 'src/cache',
      mode: 'Directory',
      expectedIsDirectory: true,
      expectedRule: '/src/cache/',
      operationId: 'op-ign-bind',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(validateAppendGitignoreRequest(ignoreWithBindings).ok).toBe(true);
    expect(
      validateAppendGitignoreRequest({
        repoId: 'repo-1',
        repoPath: 'src/cache',
        mode: 'Directory',
        operationId: 'op-ign-omit',
        expectedStateVersion: 1,
        expectedIndexVersion: 1,
      }).ok,
    ).toBe(false);
    expect(
      validateAppendGitignoreRequest({
        repoId: 'repo-1',
        repoPath: 'src/cache',
        mode: 'Directory',
        expectedIsDirectory: null,
        expectedRule: null,
        operationId: 'op-ign-null',
        expectedStateVersion: 1,
        expectedIndexVersion: 1,
      }).ok,
    ).toBe(false);
    expect(
      validateAppendGitignoreRequest({
        ...ignoreWithBindings,
        mode: 'Extension',
      }).ok,
    ).toBe(false);
    expect(
      validateAppendGitignoreRequest({
        ...ignoreWithBindings,
        expectedRule: '/src/cache/\n/extra/',
      }).ok,
    ).toBe(false);

    // P2-03：Discard 与 AppendGitignore 同样对解码后的 gitraw 反例执行统一拦截
    for (const badRaw of ['gitraw:00', 'gitraw:2e2e2f78', 'gitraw:lit:../x']) {
      expect(
        validateDiscardFilesRequest({
          repoId: 'repo-1',
          paths: [badRaw],
          expectedTargets: [
            {
              repoPath: badRaw,
              kind: 'RegularFile',
              contentSha256: sha,
              byteLen: 1,
              identityToken: '1:0:1',
              preparationToken: prepTok,
            },
          ],
          operationId: 'op-bad-raw',
          expectedStateVersion: 1,
          expectedIndexVersion: 1,
        }).ok,
      ).toBe(false);
      expect(
        validateAppendGitignoreRequest({
          repoId: 'repo-1',
          repoPath: badRaw,
          mode: 'ExactPath',
          expectedIsDirectory: false,
          expectedRule: '/bad',
          operationId: 'op-bad-raw-ign',
          expectedStateVersion: 1,
          expectedIndexVersion: 1,
        }).ok,
      ).toBe(false);
    }
  });

  it('validates repo_prepare_discard_files flow (P1-R3-05) and enforces u64 segment bounds on identityToken (P2-R3-01)', async () => {
    const sha = `sha256:${'b'.repeat(64)}`;
    const prepReq: PrepareDiscardFilesRequest = {
      repoId: 'repo-1',
      paths: ['src/a.txt', 'tmp_dir'],
    };
    expect(validatePrepareDiscardFilesRequest(prepReq).ok).toBe(true);
    expect(
      validatePrepareDiscardFilesRequest({ repoId: '', paths: ['src/a.txt'] }).ok,
    ).toBe(false);
    expect(
      validatePrepareDiscardFilesRequest({ repoId: 'repo-1', paths: [] }).ok,
    ).toBe(false);
    expect(
      validatePrepareDiscardFilesRequest({
        repoId: 'repo-1',
        paths: ['dir', 'dir/child.txt'],
      }).ok,
    ).toBe(false);
    expect(
      validatePrepareDiscardFilesRequest({
        repoId: 'repo-1',
        paths: ['../escape.txt'],
      }).ok,
    ).toBe(false);

    // 模拟前端仅凭正式 IPC：先调用 repoPrepareDiscardFiles，再原样组装 repoDiscardFiles（P2-R7-01：携带真实完整必填 preparationToken）
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const mockPrepTok = 'prep-abcdef0123456789abcdef0123456789-7-1';
    const mockPrepared: PrepareDiscardFilesResponse = {
      repoId: 'repo-1',
      stateVersion: 7,
      indexVersion: 3,
      expectedTargets: [
        {
          repoPath: 'src/a.txt',
          kind: 'RegularFile',
          contentSha256: sha,
          byteLen: 12,
          identityToken: '18446744073709551615:18446744073709551615:0',
          preparationToken: mockPrepTok,
        },
        {
          repoPath: 'tmp_dir',
          kind: 'Directory',
          contentSha256: sha,
          identityToken: '0:0:18446744073709551615',
          directoryEntries: ['tmp_dir/child.txt'],
          preparationToken: mockPrepTok,
        },
      ],
    };
    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        calls.push({ command, args });
        if (command === IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES) {
          return JSON.parse(JSON.stringify(mockPrepared));
        }
        return JSON.parse(JSON.stringify({ ok: true }));
      },
    });

    const prepared = await repoPrepareDiscardFiles(prepReq);
    const discardFromPrepared: DiscardFilesRequest = {
      repoId: prepared.repoId,
      paths: prepared.expectedTargets.map((t) => t.repoPath),
      expectedTargets: prepared.expectedTargets,
      operationId: 'op-from-prepare',
      expectedStateVersion: prepared.stateVersion,
      expectedIndexVersion: prepared.indexVersion,
    };
    expect(validateDiscardFilesRequest(discardFromPrepared).ok).toBe(true);
    await repoDiscardFiles(discardFromPrepared);

    expect(calls).toEqual([
      { command: 'repo_prepare_discard_files', args: { request: prepReq } },
      { command: 'repo_discard_files', args: { request: discardFromPrepared } },
    ]);

    // P2-R3-01：identityToken 各段 u64 边界正反例（与 Rust 校验完全对称）
    const checkToken = (identityToken: string): boolean =>
      validateDiscardFilesRequest({
        repoId: 'repo-1',
        paths: ['src/a.txt'],
        expectedTargets: [
          {
            repoPath: 'src/a.txt',
            kind: 'RegularFile',
            contentSha256: sha,
            byteLen: 1,
            identityToken,
            preparationToken: mockPrepTok,
          },
        ],
        operationId: 'op-u64-bound',
        expectedStateVersion: 1,
        expectedIndexVersion: 1,
      }).ok;

    // 合法 u64 边界值
    expect(checkToken('0:0:0')).toBe(true);
    expect(checkToken('18446744073709551615:18446744073709551615:18446744073709551615')).toBe(true);
    expect(checkToken('18446744073709551614:0:1')).toBe(true);
    // 超过 u64 最大值（2^64 = 18446744073709551616）与非法格式必须拒绝
    for (const badToken of [
      '18446744073709551616:0:1',
      '0:18446744073709551616:1',
      '0:0:18446744073709551616',
      '99999999999999999999:0:1',
      '184467440737095516150:0:1',
      '-1:0:1',
      '+1:0:1',
      '1:0',
      '1:0:1:2',
      '1:abc:1',
      '',
    ]) {
      expect(checkToken(badToken), `expected '${badToken}' to be rejected`).toBe(false);
    }
  });

  it('validates P1-R5-03 preparationToken and P1-R5-05 platform-aware POSIX vs Windows path rules', () => {
    const sha = `sha256:${'c'.repeat(64)}`;

    // P1-R5-03 / P1-R7-01：必填跨进程随机 preparationToken 合法往返（含 Missing 目标）、省略/null 及非法格式拦截
    const validNonceToken = 'prep-0123456789abcdef0123456789abcdef-2-7';
    const withPrepToken: DiscardFilesRequest = {
      repoId: 'repo-1',
      paths: ['src/a.txt', 'src/deleted.txt'],
      expectedTargets: [
        {
          repoPath: 'src/a.txt',
          kind: 'RegularFile',
          contentSha256: sha,
          byteLen: 10,
          identityToken: '1:0:5',
          preparationToken: validNonceToken,
        },
        {
          repoPath: 'src/deleted.txt',
          kind: 'Missing',
          preparationToken: validNonceToken,
        },
      ],
      operationId: 'op-prep-token',
      expectedStateVersion: 2,
      expectedIndexVersion: 1,
    };
    expect(validateDiscardFilesRequest(withPrepToken).ok).toBe(true);

    // P1-R7-01：省略或传 null 的 preparationToken 必须被前端校验直接拒绝
    expect(
      validateDiscardFilesRequest({
        ...withPrepToken,
        expectedTargets: [
          {
            repoPath: 'src/a.txt',
            kind: 'RegularFile',
            contentSha256: sha,
            byteLen: 10,
            identityToken: '1:0:5',
          },
          withPrepToken.expectedTargets[1],
        ],
      }).ok,
      'omitted preparationToken must be rejected',
    ).toBe(false);
    expect(
      validateDiscardFilesRequest({
        ...withPrepToken,
        expectedTargets: [
          withPrepToken.expectedTargets[0],
          {
            repoPath: 'src/deleted.txt',
            kind: 'Missing',
            preparationToken: null,
          },
        ],
      }).ok,
      'null preparationToken on Missing target must be rejected',
    ).toBe(false);

    for (const badPrep of [
      '',
      'bad-token',
      'prep-2-7',
      'prep-0123456789abcdef0123456789abcdef-0-1',
      'prep-0123456789abcdef0123456789abcdef-1-0',
      'prep-0123456789abcdef0123456789abcdef-1',
      'prep-0123456789abcdef0123456789abcdef-1-2-3',
      'prep-shortnonce-1-1',
      'prep-zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz-1-1',
      'prep-0123456789abcdef0123456789abcdef-18446744073709551616-1',
    ]) {
      expect(
        validateDiscardFilesRequest({
          ...withPrepToken,
          expectedTargets: [
            { ...withPrepToken.expectedTargets[0], preparationToken: badPrep },
            withPrepToken.expectedTargets[1],
          ],
        }).ok,
        `expected preparationToken '${badPrep}' to be rejected`,
      ).toBe(false);
    }

    // P1-R5-05：POSIX 允许字面反斜杠文件名（`\draft.txt`）与单目录名（`cache\..\empty`），同时 Windows 必须严格拒绝
    for (const posixPath of [
      '\\draft.txt',
      'cache\\..\\empty',
      'u/cache\\..\\empty',
      'u/cache\\..\\empty/note.txt',
    ]) {
      const prepReq: PrepareDiscardFilesRequest = {
        repoId: 'repo-1',
        paths: [posixPath],
      };
      expect(
        validatePrepareDiscardFilesRequest(prepReq, { pathPlatform: 'posix' })
          .ok,
        `POSIX prepare must allow '${posixPath}'`,
      ).toBe(true);
      expect(
        validatePrepareDiscardFilesRequest(prepReq, { pathPlatform: 'windows' })
          .ok,
        `Windows prepare must reject '${posixPath}'`,
      ).toBe(false);

      const discardReq: DiscardFilesRequest = {
        repoId: 'repo-1',
        paths: [posixPath],
        expectedTargets: [
          {
            repoPath: posixPath,
            kind: 'RegularFile',
            contentSha256: sha,
            byteLen: 5,
            identityToken: '1:0:8',
            preparationToken: 'prep-0123456789abcdef0123456789abcdef-1-3',
          },
        ],
        operationId: 'op-posix-bs',
        expectedStateVersion: 1,
        expectedIndexVersion: 1,
      };
      expect(
        validateDiscardFilesRequest(discardReq, { pathPlatform: 'posix' }).ok,
        `POSIX discard must allow '${posixPath}'`,
      ).toBe(true);
      expect(
        validateDiscardFilesRequest(discardReq, { pathPlatform: 'windows' }).ok,
        `Windows discard must reject '${posixPath}'`,
      ).toBe(false);
    }

    // POSIX 目录预览/执行中 directoryEntries 含 `u/cache\..\empty` 同样可通过，Windows 拒绝
    const posixDirDiscard: DiscardFilesRequest = {
      repoId: 'repo-1',
      paths: ['u'],
      expectedTargets: [
        {
          repoPath: 'u',
          kind: 'Directory',
          contentSha256: sha,
          identityToken: '1:0:9',
          directoryEntries: ['u/a.txt', 'u/cache\\..\\empty'],
          preparationToken: 'prep-0123456789abcdef0123456789abcdef-1-4',
        },
      ],
      operationId: 'op-posix-dir-bs',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(
      validateDiscardFilesRequest(posixDirDiscard, { pathPlatform: 'posix' })
        .ok,
    ).toBe(true);
    expect(
      validateDiscardFilesRequest(posixDirDiscard, { pathPlatform: 'windows' })
        .ok,
    ).toBe(false);

    // Windows 盘符前缀与反斜杠 .git 段必须拒绝
    for (const winForbidden of ['C:\\repo\\file.txt', 'sub\\.git\\config']) {
      expect(
        validatePrepareDiscardFilesRequest(
          { repoId: 'repo-1', paths: [winForbidden] },
          { pathPlatform: 'windows' },
        ).ok,
      ).toBe(false);
    }
  });

  it('allows TAB in expectedRule for exact ignore (P1-R6-11) and checks 65,536 paths linearly (P2-R6-02)', () => {
    // P1-R6-11：含制表符 TAB 的合法文件名 `a\tb.log` 编码为 `gitraw:6109622e6c6f67`，对应精确规则 `/a\tb.log` 必须通过
    const tabIgnoreReq: AppendGitignoreRequest = {
      repoId: 'repo-1',
      repoPath: 'gitraw:6109622e6c6f67',
      mode: 'ExactPath',
      expectedIsDirectory: false,
      expectedRule: '/a\tb.log',
      operationId: 'op-tab-ignore',
      expectedStateVersion: 1,
      expectedIndexVersion: 1,
    };
    expect(validateAppendGitignoreRequest(tabIgnoreReq).ok).toBe(true);

    // 继续严格拒绝 NUL、CR、LF、纯空白与其它非 TAB 控制字符
    for (const badRule of [
      '',
      '   \t  ',
      '/a\0b.log',
      '/a\nb.log',
      '/a\rb.log',
      '/a\u0007b.log',
      '/a\u001bb.log',
      '/a\u007fb.log',
    ]) {
      expect(
        validateAppendGitignoreRequest({ ...tabIgnoreReq, expectedRule: badRule })
          .ok,
        `expected illegal expectedRule ${JSON.stringify(badRule)} to be rejected`,
      ).toBe(false);
    }

    // P2-R6-02：65,536 条互不重叠路径的前缀冲突检查线性通过且精准识别重叠父子路径
    const bigPaths: string[] = [];
    for (let i = 0; i < 65536; i += 1) {
      bigPaths.push(`d${Math.floor(i / 256)}/s${Math.floor(i / 16) % 16}/f_${i}.txt`);
    }
    const startMs = Date.now();
    expect(
      validatePrepareDiscardFilesRequest(
        { repoId: 'repo-1', paths: bigPaths },
        { pathPlatform: 'posix' },
      ).ok,
    ).toBe(true);
    expect(Date.now() - startMs).toBeLessThan(5000);

    expect(
      validatePrepareDiscardFilesRequest(
        { repoId: 'repo-1', paths: [...bigPaths, 'd0/s0'] },
        { pathPlatform: 'posix' },
      ).ok,
    ).toBe(false);

    // 保留平台分隔符语义：Windows 视 `\` 为分隔符拦截，POSIX 视 `\` 为字面文件名字符放行
    expect(
      validatePrepareDiscardFilesRequest(
        { repoId: 'repo-1', paths: ['dir', 'dir\\child.txt'] },
        { pathPlatform: 'posix' },
      ).ok,
    ).toBe(true);
    expect(
      validatePrepareDiscardFilesRequest(
        { repoId: 'repo-1', paths: ['dir', 'dir\\child.txt'] },
        { pathPlatform: 'windows' },
      ).ok,
    ).toBe(false);
  });
});
