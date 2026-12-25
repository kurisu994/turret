<script lang="ts">
  // 提交作者本地确定性头像占位组件
  // 严格仅基于 authorName 生成 1-2 字符缩写与语义配色，绝不接触邮箱、绝不渲染外部图片元素或发起网络请求。
  import { buildAuthorAvatarModel } from './commit-author-avatar';

  let {
    authorName,
  }: {
    authorName: string;
  } = $props();

  const avatar = $derived(buildAuthorAvatarModel(authorName));
  const paletteClass = $derived(
    avatar.isFallback
      ? 'commit-avatar-fallback'
      : `commit-avatar-palette-${avatar.paletteIndex}`,
  );
</script>

<span
  class={['commit-author-avatar', paletteClass]}
  data-testid="commit-author-avatar"
  data-avatar-palette={avatar.paletteIndex}
  data-avatar-fallback={avatar.isFallback ? 'true' : 'false'}
  aria-hidden="true"
>
  {avatar.initials}
</span>

<style>
  .commit-author-avatar {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--commit-avatar-size);
    height: var(--commit-avatar-size);
    min-width: var(--commit-avatar-size);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--commit-avatar-border, var(--commit-avatar-fallback-border));
    background: var(--commit-avatar-bg, var(--commit-avatar-fallback-bg));
    color: var(--commit-avatar-text, var(--commit-avatar-fallback-text));
    font-family: var(--font-sans);
    font-size: var(--commit-avatar-font-size);
    font-weight: 600;
    line-height: 1;
    letter-spacing: var(--commit-avatar-letter-spacing);
    flex-shrink: 0;
    box-sizing: border-box;
    overflow: hidden;
    user-select: none;
    -webkit-user-select: none;
  }

  .commit-avatar-fallback {
    --commit-avatar-bg: var(--commit-avatar-fallback-bg);
    --commit-avatar-text: var(--commit-avatar-fallback-text);
    --commit-avatar-border: var(--commit-avatar-fallback-border);
  }

  .commit-avatar-palette-0 {
    --commit-avatar-bg: var(--commit-avatar-bg-0);
    --commit-avatar-text: var(--commit-avatar-text-0);
    --commit-avatar-border: var(--commit-avatar-border-0);
  }

  .commit-avatar-palette-1 {
    --commit-avatar-bg: var(--commit-avatar-bg-1);
    --commit-avatar-text: var(--commit-avatar-text-1);
    --commit-avatar-border: var(--commit-avatar-border-1);
  }

  .commit-avatar-palette-2 {
    --commit-avatar-bg: var(--commit-avatar-bg-2);
    --commit-avatar-text: var(--commit-avatar-text-2);
    --commit-avatar-border: var(--commit-avatar-border-2);
  }

  .commit-avatar-palette-3 {
    --commit-avatar-bg: var(--commit-avatar-bg-3);
    --commit-avatar-text: var(--commit-avatar-text-3);
    --commit-avatar-border: var(--commit-avatar-border-3);
  }

  .commit-avatar-palette-4 {
    --commit-avatar-bg: var(--commit-avatar-bg-4);
    --commit-avatar-text: var(--commit-avatar-text-4);
    --commit-avatar-border: var(--commit-avatar-border-4);
  }

  .commit-avatar-palette-5 {
    --commit-avatar-bg: var(--commit-avatar-bg-5);
    --commit-avatar-text: var(--commit-avatar-text-5);
    --commit-avatar-border: var(--commit-avatar-border-5);
  }

  .commit-avatar-palette-6 {
    --commit-avatar-bg: var(--commit-avatar-bg-6);
    --commit-avatar-text: var(--commit-avatar-text-6);
    --commit-avatar-border: var(--commit-avatar-border-6);
  }

  .commit-avatar-palette-7 {
    --commit-avatar-bg: var(--commit-avatar-bg-7);
    --commit-avatar-text: var(--commit-avatar-text-7);
    --commit-avatar-border: var(--commit-avatar-border-7);
  }
</style>
