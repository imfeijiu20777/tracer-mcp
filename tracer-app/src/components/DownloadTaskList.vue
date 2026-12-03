<script setup lang="ts">
// 页内下载进度面板（wireframe 描边进度条）。
// 移动端完成的卡片保留并提供「打开 / 分享」出口（方案 A）：文件在应用私有目录，
// 没有系统文件管理器落点，卡片就是交付入口
import type { DownloadStatus, DownloadTask } from "../types";
import { formatSize } from "../utils/format";

defineProps<{ tasks: DownloadTask[]; mobile?: boolean }>();

defineEmits<{
  (e: "open-file", task: DownloadTask): void;
  (e: "share-file", task: DownloadTask): void;
  (e: "dismiss", taskId: string): void;
}>();

function progressValue(task: DownloadTask): number {
  if (task.status === "finished") return 1;
  if (task.size <= 0) return 0;
  return Math.min(1, Math.max(0, task.downloaded / task.size));
}

function statusText(status: DownloadStatus): string {
  if (status === "downloading") return "Downloading";
  if (status === "finished") return "Finished";
  return "Failed";
}
</script>

<template>
  <q-list v-if="tasks.length" separator class="wf-list wf-downloads">
    <q-item v-for="task in tasks" :key="task.id" class="wf-card">
      <q-item-section>
        <q-item-label class="wf-card-title">{{ task.filename }}</q-item-label>
        <div class="wf-progress">
          <div
            class="wf-progress-bar"
            :style="{ width: Math.round(progressValue(task) * 100) + '%' }"
          ></div>
        </div>
        <q-item-label caption class="wf-card-sub">
          {{ statusText(task.status) }} ·
          {{ formatSize(task.downloaded) }} / {{ formatSize(task.size) }}
        </q-item-label>
        <!-- 移动端完成卡片操作区：打开 / 分享（经 FileProvider 交付）+ 关闭 -->
        <div v-if="mobile && task.status === 'finished'" class="row q-gutter-xs q-mt-xs">
          <q-btn
            v-if="task.outPath"
            flat
            dense
            no-caps
            size="sm"
            color="black"
            label="Open"
            @click="$emit('open-file', task)"
          />
          <q-btn
            v-if="task.outPath"
            flat
            dense
            no-caps
            size="sm"
            color="black"
            label="Share"
            @click="$emit('share-file', task)"
          />
          <q-btn
            flat
            dense
            size="sm"
            color="black"
            icon="close"
            @click="$emit('dismiss', task.id)"
          />
        </div>
      </q-item-section>
      <q-item-section side>
        <q-badge outline color="black" class="wf-badge">
          {{ Math.round(progressValue(task) * 100) }}%
        </q-badge>
      </q-item-section>
    </q-item>
  </q-list>
</template>
