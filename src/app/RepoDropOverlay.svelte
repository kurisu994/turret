<script lang="ts">
  // 窗口级本地仓库文件夹拖拽悬停提示遮罩（纯视觉引导，不影响底层原生 DragDrop 事件接收）
  let { visible = false }: { visible: boolean } = $props();
</script>

{#if visible}
  <div
    class="repo-drop-overlay"
    data-testid="repo-drop-overlay"
    role="status"
    aria-live="polite"
    aria-label="松开以打开拖入的本地 Git 仓库"
  >
    <div class="repo-drop-card">
      <svg
        class="repo-drop-icon"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path d="M3 6.5A2.5 2.5 0 0 1 5.5 4h4.1l2 2.25H18.5A2.5 2.5 0 0 1 21 8.75v8.75A2.5 2.5 0 0 1 18.5 20h-13A2.5 2.5 0 0 1 3 17.5V6.5Z" />
        <path d="M12 10.5v5" />
        <path d="M9.5 13h5" />
      </svg>
      <div class="repo-drop-title">松开以打开本地 Git 仓库</div>
      <div class="repo-drop-subtitle">
        支持单个或多个本地仓库目录；已打开的仓库会自动聚焦对应窗口
      </div>
    </div>
  </div>
{/if}

<style>
  .repo-drop-overlay {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-4);
    background: var(--bg-overlay, rgba(15, 23, 42, 0.42));
    pointer-events: none;
    box-sizing: border-box;
  }

  .repo-drop-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: var(--space-2);
    max-width: 26rem;
    padding: var(--space-4);
    border: 2px dashed var(--accent-primary);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    text-align: center;
  }

  .repo-drop-icon {
    width: 2rem;
    height: 2rem;
    color: var(--accent-primary);
  }

  .repo-drop-title {
    font-family: var(--font-sans);
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .repo-drop-subtitle {
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }
</style>
