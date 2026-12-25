// 书签、最近仓库列表 DTO 与存储快照/变更请求校验

import type { M11ValidationResult } from './validation';
import {
  MAX_JS_SAFE_INT,
  isPlainObject,
  isSafeNonNegativeInt,
  validateNullableNonEmptyField,
  validateRequiredNonEmptyField,
  validateU32Field,
} from './validation';

/** 书签分组文件夹节点 */
export interface BookmarkFolder {
  id: string;
  name: string;
  parentId: string | null;
  sortOrder: number;
}

/** 书签列表展示用的仓库轻量状态摘要 */
export interface BookmarkRepoSummary {
  repoId: string | null;
  headRef: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  dirty: boolean;
  lastFetchTimestampMs: number | null;
}

/** 持久化书签条目 */
export interface BookmarkEntry {
  id: string;
  name: string;
  worktreePath: string;
  canonicalGitDirPath: string;
  folderId: string | null;
  sortOrder: number;
  addedAtMs: number;
  summary: BookmarkRepoSummary | null;
}

/** 最近打开仓库记录 */
export interface RecentRepoEntry {
  worktreePath: string;
  canonicalGitDirPath: string;
  displayName: string;
  lastOpenedAtMs: number;
}

/** 书签与最近列表存储快照 */
export interface BookmarkStoreSnapshot {
  schemaVersion: number;
  folders: BookmarkFolder[];
  bookmarks: BookmarkEntry[];
  recents: RecentRepoEntry[];
}

/** 书签与文件夹变更请求（按 kind 判别联合） */
export type BookmarkMutationRequest =
  | {
      kind: 'addBookmark';
      name: string;
      worktreePath: string;
      folderId: string | null;
    }
  | {
      kind: 'updateBookmark';
      bookmarkId: string;
      name: string;
      folderId: string | null;
    }
  | {
      kind: 'removeBookmark';
      bookmarkId: string;
    }
  | {
      kind: 'createFolder';
      name: string;
      parentId: string | null;
    }
  | {
      kind: 'renameFolder';
      folderId: string;
      name: string;
    }
  | {
      kind: 'removeFolder';
      folderId: string;
    }
  | {
      kind: 'reorder';
      folderIds: string[];
      bookmarkIds: string[];
    };

/** 校验书签文件夹条目（含 `sortOrder` 的 `0..=MAX_U32` 整数边界校验） */
export function validateBookmarkFolder(
  folder: BookmarkFolder,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(folder)) {
    return { ok: false, errors: ['BookmarkFolder 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(folder.id, 'id', errors);
  validateRequiredNonEmptyField(folder.name, 'name', errors);
  validateNullableNonEmptyField(folder.parentId, 'parentId', errors);
  validateU32Field(folder.sortOrder, 'sortOrder', errors, 0);

  return { ok: errors.length === 0, errors };
}

/** 校验书签条目（含 `sortOrder`/`ahead`/`behind` 的 `u32` 边界与时间戳安全整数校验） */
export function validateBookmarkEntry(
  entry: BookmarkEntry,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(entry)) {
    return { ok: false, errors: ['BookmarkEntry 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(entry.id, 'id', errors);
  validateRequiredNonEmptyField(entry.name, 'name', errors);
  validateRequiredNonEmptyField(entry.worktreePath, 'worktreePath', errors);
  validateRequiredNonEmptyField(
    entry.canonicalGitDirPath,
    'canonicalGitDirPath',
    errors,
  );
  validateNullableNonEmptyField(entry.folderId, 'folderId', errors);
  validateU32Field(entry.sortOrder, 'sortOrder', errors, 0);
  if (!isSafeNonNegativeInt(entry.addedAtMs)) {
    errors.push(`addedAtMs 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`);
  }
  if (entry.summary !== null) {
    if (!isPlainObject(entry.summary)) {
      errors.push('summary 必须为 null 或摘要对象。');
    } else {
      validateNullableNonEmptyField(
        entry.summary.repoId,
        'summary.repoId',
        errors,
      );
      validateNullableNonEmptyField(
        entry.summary.headRef,
        'summary.headRef',
        errors,
      );
      validateU32Field(entry.summary.ahead, 'summary.ahead', errors, 0);
      validateU32Field(entry.summary.behind, 'summary.behind', errors, 0);
      if (typeof entry.summary.diverged !== 'boolean') {
        errors.push('summary.diverged 必须为布尔值。');
      }
      if (typeof entry.summary.dirty !== 'boolean') {
        errors.push('summary.dirty 必须为布尔值。');
      }
      if (
        entry.summary.lastFetchTimestampMs !== null &&
        !isSafeNonNegativeInt(entry.summary.lastFetchTimestampMs)
      ) {
        errors.push(
          `summary.lastFetchTimestampMs 必须为 null 或 0..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验书签存储快照（含 `schemaVersion`、`sortOrder` 与时间戳整数边界） */
export function validateBookmarkStoreSnapshot(
  snapshot: BookmarkStoreSnapshot,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(snapshot)) {
    return { ok: false, errors: ['BookmarkStoreSnapshot 必须为普通对象。'] };
  }

  validateU32Field(snapshot.schemaVersion, 'schemaVersion', errors, 1);

  if (!Array.isArray(snapshot.folders)) {
    errors.push('folders 必须为数组。');
  } else {
    snapshot.folders.forEach((folder, idx) => {
      const res = validateBookmarkFolder(folder);
      for (const err of res.errors) {
        errors.push(`folders[${idx}]: ${err}`);
      }
    });
  }

  if (!Array.isArray(snapshot.bookmarks)) {
    errors.push('bookmarks 必须为数组。');
  } else {
    snapshot.bookmarks.forEach((entry, idx) => {
      const res = validateBookmarkEntry(entry);
      for (const err of res.errors) {
        errors.push(`bookmarks[${idx}]: ${err}`);
      }
    });
  }

  if (!Array.isArray(snapshot.recents)) {
    errors.push('recents 必须为数组。');
  } else {
    snapshot.recents.forEach((recent, idx) => {
      if (!isPlainObject(recent)) {
        errors.push(`recents[${idx}] 必须为普通对象。`);
        return;
      }
      validateRequiredNonEmptyField(
        recent.worktreePath,
        `recents[${idx}].worktreePath`,
        errors,
      );
      validateRequiredNonEmptyField(
        recent.canonicalGitDirPath,
        `recents[${idx}].canonicalGitDirPath`,
        errors,
      );
      validateRequiredNonEmptyField(
        recent.displayName,
        `recents[${idx}].displayName`,
        errors,
      );
      if (!isSafeNonNegativeInt(recent.lastOpenedAtMs)) {
        errors.push(
          `recents[${idx}].lastOpenedAtMs 必须为 0..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    });
  }

  return { ok: errors.length === 0, errors };
}

/** 校验书签与分组变更请求 */
export function validateBookmarkMutationRequest(
  request: BookmarkMutationRequest,
): M11ValidationResult {
  const errors: string[] = [];
  const raw: unknown = request;
  if (!isPlainObject(raw)) {
    return { ok: false, errors: ['BookmarkMutationRequest 必须为普通对象。'] };
  }

  const kind: unknown = Reflect.get(raw, 'kind');
  switch (kind) {
    case 'addBookmark':
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'worktreePath'),
        'worktreePath',
        errors,
      );
      validateNullableNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      break;
    case 'updateBookmark':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'bookmarkId'),
        'bookmarkId',
        errors,
      );
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      validateNullableNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      break;
    case 'removeBookmark':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'bookmarkId'),
        'bookmarkId',
        errors,
      );
      break;
    case 'createFolder':
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      validateNullableNonEmptyField(
        Reflect.get(raw, 'parentId'),
        'parentId',
        errors,
      );
      break;
    case 'renameFolder':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      break;
    case 'removeFolder':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      break;
    case 'reorder': {
      const folderIds: unknown = Reflect.get(raw, 'folderIds');
      const bookmarkIds: unknown = Reflect.get(raw, 'bookmarkIds');
      if (!Array.isArray(folderIds)) {
        errors.push('folderIds 必须为字符串数组。');
      } else {
        folderIds.forEach((id, idx) =>
          validateRequiredNonEmptyField(id, `folderIds[${idx}]`, errors),
        );
      }
      if (!Array.isArray(bookmarkIds)) {
        errors.push('bookmarkIds 必须为字符串数组。');
      } else {
        bookmarkIds.forEach((id, idx) =>
          validateRequiredNonEmptyField(id, `bookmarkIds[${idx}]`, errors),
        );
      }
      break;
    }
    default:
      errors.push(`未知的 BookmarkMutationRequest.kind "${String(kind)}"。`);
  }

  return { ok: errors.length === 0, errors };
}
