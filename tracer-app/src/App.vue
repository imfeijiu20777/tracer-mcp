<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { getVersion } from "@tauri-apps/api/app";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { save } from "@tauri-apps/plugin-dialog";
import { useQuasar } from "quasar";

import type {
  DownloadFailedPayload,
  DownloadFinishedPayload,
  DownloadProgressPayload,
  DownloadTask,
  FileNotice,
  NoteNoticePayload,
  RawPayload,
  UserTicket,
  ZNote,
} from "./types";
import { formatSize } from "./utils/format";
import AppHeader from "./components/AppHeader.vue";
import DownloadTaskList from "./components/DownloadTaskList.vue";
import NoticeList from "./components/NoticeList.vue";
import LoginPage from "./components/LoginPage.vue";
import DetailDialog from "./components/DetailDialog.vue";
import NotesPanel from "./components/NotesPanel.vue";
import NoteDialog from "./components/NoteDialog.vue";

const $q = useQuasar();

// ---- 页面状态 ----
const detailDialog = ref(false);
// 登录状态：false 显示登录页（首次进入 / 退出登录后），true 显示主界面
const loggedIn = ref(false);

const serverKeyInput = ref("");
const nameInput = ref("");
const connecting = ref(false);
// 已注册的姓名（set_name 成功后记录）与应用版本号，展示在头部
const registeredName = ref("");
const appVersion = ref("");
// 连接状态：未连接显示红点，连接后显示绿点 + Relay/P2P
const connected = ref(false);
const connType = ref<"relay" | "p2p" | "">("");
const connTypeLabel = computed(() => (connType.value === "relay" ? "Relay" : "P2P"));

const fileNotices = ref<FileNotice[]>([]);
const selected = ref<FileNotice | null>(null);
const preparingDownload = ref(false);
const downloadTasks = ref<DownloadTask[]>([]);
// 是否移动端构建（后端 cfg(mobile)）：跳过保存对话框、完成后卡片保留提供「打开 / 分享」出口
const isMobile = ref(false);

// ---- 笔记页状态 ----
const activeTab = ref<"notices" | "notes">("notices");
const notes = ref<ZNote[]>([]);
const syncing = ref(false);
const noteDialog = ref(false);
const editingNote = ref<ZNote | null>(null);
const noteTitle = ref("");
const noteContent = ref("");

// 正在下载中的 ticker 列表，用于通知列表行内「下载中」徽标
const downloadingTickers = computed(() =>
  downloadTasks.value
    .filter((task) => task.status === "downloading")
    .map((task) => task.ticker),
);

const isSelectedDownloading = computed(
  () => !!selected.value && isTickerDownloading(selected.value.ticker),
);

// ---- 事件监听 ----
let unlisten: UnlistenFn | null = null;

async function loadRecords() {
  try {
    const records = await invoke<RawPayload[]>("query_records");
    // 通知按「从新到旧」展示：后端为追加顺序（旧→新），这里反转
    fileNotices.value = records
      .filter((r): r is { FileNotice: FileNotice } => "FileNotice" in r)
      .map((r) => r.FileNotice)
      .reverse();
  } catch (e) {
    console.error("query_records failed", e);
  }
}

// ---- 笔记动作 ----
async function loadNotes() {
  try {
    notes.value = await invoke<ZNote[]>("list_notes");
  } catch (e) {
    console.error("list_notes failed", e);
  }
}

// 切到 Notes tab 时刷新本地笔记
watch(activeTab, (tab) => {
  if (tab === "notes") void loadNotes();
});

// 两阶段增量同步：返回值即最新列表；syncing 守卫避免重复触发
async function doSync() {
  if (syncing.value) return;
  syncing.value = true;
  try {
    notes.value = await invoke<ZNote[]>("sync_notes");
  } catch (e) {
    $q.notify({ type: "negative", position: "top", message: String(e) });
  } finally {
    syncing.value = false;
  }
}

function openNewNote() {
  editingNote.value = null;
  noteTitle.value = "";
  noteContent.value = "";
  noteDialog.value = true;
}

function openEditNote(note: ZNote) {
  editingNote.value = note;
  noteTitle.value = note.title ?? "";
  noteContent.value = note.content;
  noteDialog.value = true;
}

// 保存：有 editingNote 走更新，否则新增；空标题传 null
async function submitNote() {
  const title = noteTitle.value.trim() || null;
  const content = noteContent.value;
  if (!content.trim()) return;
  try {
    if (editingNote.value) {
      await invoke("update_note", { id: editingNote.value.id, title, content });
    } else {
      await invoke("add_note", { title, content });
    }
    noteDialog.value = false;
    await loadNotes();
  } catch (e) {
    $q.notify({ type: "negative", position: "top", message: String(e) });
  }
}

// 删除：弹框确认后墓碑删除，随下次同步传播到服务端
function deleteNote(note: ZNote) {
  $q.dialog({
    title: "Delete note",
    message: `Delete "${note.title || "Untitled"}"? The deletion will be synced to the server.`,
    cancel: true,
    persistent: true,
  }).onOk(async () => {
    try {
      await invoke("delete_note", { id: note.id });
      await loadNotes();
    } catch (e) {
      $q.notify({ type: "negative", position: "top", message: String(e) });
    }
  });
}

onMounted(async () => {
  // 读取应用版本号展示在头部
  try {
    appVersion.value = await getVersion();
  } catch (e) {
    console.error("getVersion failed", e);
  }
  // 移动端构建：下载跳过保存对话框、完成后卡片保留提供「打开 / 分享」出口
  try {
    isMobile.value = await invoke<boolean>("is_mobile");
  } catch (e) {
    console.error("is_mobile failed", e);
  }
  // 进入先挂事件监听，再按环境变量决定自动连接还是弹框输入
  unlisten = await listen("record-event", (event) => {
    const payload = event.payload as Record<string, unknown>;
    // 连接建立 / 路径切换：更新连接状态与中继·P2P 类型
    if ("Connection" in payload) {
      const data = payload.Connection as { conn_type: "relay" | "p2p" };
      connected.value = true;
      connType.value = data.conn_type;
      return;
    }
    // 连接断开：红点 + 提示当前为未连接。笔记可离线继续使用，
    // 需要重连时走「退出登录」回登录页重新连接（init_server 重建服务）
    if ("DisConnection" in payload) {
      connected.value = false;
      connType.value = "";
      $q.notify({
        type: "warning",
        position: "top",
        timeout: 5000,
        message:
          "Disconnected. Notes still work offline; use Logout and re-login to reconnect.",
      });
      return;
    }
    // 后端在收到新消息时发出 MessageUpdate，此时拉取最新记录
    if ("MessageUpdate" in payload) {
      void loadRecords();
      return;
    }
    // 笔记投递通知：提示并自动两阶段同步取回新笔记
    if ("NoteNotice" in payload) {
      const data = payload.NoteNotice as NoteNoticePayload;
      $q.notify({
        type: "info",
        position: "top",
        message: `New note: ${data.title || "Untitled"}`,
      });
      void doSync();
      return;
    }
    if ("DownloadProgress" in payload) {
      const data = payload.DownloadProgress as DownloadProgressPayload;
      updateDownloadProgress(data.task_id, data.downloaded);
      return;
    }
    if ("DownloadFinished" in payload) {
      const data = payload.DownloadFinished as DownloadFinishedPayload;
      finishDownloadTask(data.task_id, data.size);
      return;
    }
    if ("DownloadFailed" in payload) {
      const data = payload.DownloadFailed as DownloadFailedPayload;
      failDownloadTask(data.task_id, data.error);
    }
  });

  // 读本地保存的登录凭证（user_ticket）：有则填充并自动连接，没有则停在登录页等输入
  let saved: UserTicket | null = null;
  try {
    saved = await invoke<UserTicket | null>("get_user_ticket");
  } catch (e) {
    console.error("get_user_ticket failed", e);
  }
  if (saved) {
    nameInput.value = saved.name;
    serverKeyInput.value = saved.ticket;
    await submitLogin();
  }
});

onBeforeUnmount(() => {
  unlisten?.();
});

// ---- 流程动作 ----
// 登录：保存凭证到 SQLite → init_server 建连（内部先拆旧服务）→ 注册名称 → 进主界面。
// 首次手动输入与二次启动自动连接共用；失败停在登录页，可修改后重试
async function submitLogin() {
  if (connecting.value) return;
  const name = nameInput.value.trim();
  const ticket = serverKeyInput.value.trim();
  if (!name || !ticket) {
    $q.notify({
      type: "warning",
      position: "top",
      message: "Please enter both account and ticket",
    });
    return;
  }
  connecting.value = true;
  try {
    await invoke("save_user_ticket", { name, ticket });
    await invoke("init_server", { serverId: ticket });
    await invoke("set_name", { name });
    registeredName.value = name;
    loggedIn.value = true;
    await loadRecords();
    await loadNotes();
  } catch (e) {
    $q.notify({ type: "negative", position: "top", message: String(e) });
  } finally {
    connecting.value = false;
  }
}

// 退出登录：确认后调 logout 拆掉 init_server 建立的服务并清空名称，
// 回登录页并重新查询凭证填充当前 ticket 和账号，便于重新登录 / 换号
function logout() {
  $q.dialog({
    title: "Logout",
    message:
      "Disconnect and return to the login page? Notes stay local and can be synced after re-login.",
    cancel: true,
    persistent: true,
  }).onOk(async () => {
    try {
      await invoke("logout");
    } catch (e) {
      $q.notify({ type: "negative", position: "top", message: String(e) });
    }
    connected.value = false;
    connType.value = "";
    registeredName.value = "";
    loggedIn.value = false;
    fileNotices.value = [];
    downloadTasks.value = [];
    notes.value = [];
    // 退出登录界面显示当前的 ticket 和用户名
    try {
      const saved = await invoke<UserTicket | null>("get_user_ticket");
      if (saved) {
        nameInput.value = saved.name;
        serverKeyInput.value = saved.ticket;
      }
    } catch (e) {
      console.error("get_user_ticket failed", e);
    }
  });
}

function openDetail(item: FileNotice) {
  selected.value = item;
  detailDialog.value = true;
}

// ---- 下载任务管理 ----
function createDownloadTaskId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `download-${Date.now()}-${Math.random().toString(36).slice(2, 11)}`;
}

function findDownloadTask(taskId: string): DownloadTask | undefined {
  return downloadTasks.value.find((task) => task.id === taskId);
}

function updateDownloadProgress(taskId: string, downloaded: number) {
  const task = findDownloadTask(taskId);
  if (!task || task.status !== "downloading") return;
  const next = Math.max(task.downloaded, downloaded);
  task.downloaded = task.size > 0 ? Math.min(next, task.size) : next;
}

function finishDownloadTask(taskId: string, size: number) {
  const task = findDownloadTask(taskId);
  if (!task || task.status !== "downloading") return;
  task.status = "finished";
  task.size = size > 0 ? size : task.size;
  task.downloaded = task.size;
  task.error = undefined;
  $q.notify({
    type: "positive",
    position: "top",
    timeout: 2500,
    message: `Download complete: ${task.filename}`,
    caption: formatSize(task.size),
  });
  // 移动端：文件在应用私有目录，卡片保留作为「打开 / 分享」出口；
  // 桌面端：文件已在用户所选目录，完成即移除
  if (!isMobile.value) removeDownloadTask(taskId);
}

function failDownloadTask(taskId: string, error: string) {
  const task = findDownloadTask(taskId);
  if (!task || task.status !== "downloading") return;
  task.status = "failed";
  task.error = error;
  $q.notify({
    type: "negative",
    position: "top",
    timeout: 6000,
    message: `Download failed: ${task.filename}`,
    caption: error || "Unknown error",
  });
  removeDownloadTask(taskId);
}

function removeDownloadTask(taskId: string) {
  const index = downloadTasks.value.findIndex((task) => task.id === taskId);
  if (index >= 0) downloadTasks.value.splice(index, 1);
}

function isTickerDownloading(ticker: string): boolean {
  return downloadTasks.value.some(
    (task) => task.ticker === ticker && task.status === "downloading",
  );
}

// 点击卡片后，用户确认「是」即调用后端 download：
// 桌面端先弹出系统保存对话框选择保存目录与文件名，把选出的完整路径传给后端；
// 移动端跳过对话框，后端直接导出到应用数据目录的 downloads/（方案 A 默认路径）。
// 每次下载都会生成一个只使用一次的 task_id，后端按这个 id 回推进度事件。
async function downloadFile(item: FileNotice) {
  if (isTickerDownloading(item.ticker)) {
    $q.notify({
      type: "warning",
      position: "top",
      message: `${item.filename} is already downloading`,
    });
    return;
  }

  // 移动端：不弹保存对话框，直接用默认路径；桌面端：用户选出完整路径
  let outPath: string | null = null;
  if (!isMobile.value) {
    preparingDownload.value = true;
    try {
      outPath = await save({
        title: "Choose save location",
        defaultPath: item.filename,
      });
    } catch (e) {
      $q.notify({
        type: "negative",
        position: "top",
        message: `Failed to choose save location: ${String(e)}`,
      });
      return;
    } finally {
      preparingDownload.value = false;
    }

    if (!outPath) {
      $q.notify({ type: "info", position: "top", message: "Download canceled" });
      return;
    }
  }

  const task: DownloadTask = {
    id: createDownloadTaskId(),
    filename: item.filename,
    ticker: item.ticker,
    size: item.size,
    downloaded: 0,
    status: "downloading",
  };
  downloadTasks.value.unshift(task);
  detailDialog.value = false;

  try {
    // 命令在下载并导出完成后返回最终落盘路径（移动端可能是加序号后的路径），
    // 回填给任务卡片作为「打开 / 分享」的入口
    const resolved = await invoke<string>("download", {
      taskId: task.id,
      ticker: item.ticker,
      fileName: item.filename,
      outFileName: outPath,
    });
    task.outPath = resolved;
    // 完成由 DownloadFinished 事件驱动为主，这里兜底（事件丢失时）确保进入完成态
    finishDownloadTask(task.id, task.size);
  } catch (e) {
    failDownloadTask(task.id, String(e));
  }
}

// 完成卡片的「打开」：移动端经 FileProvider 交给系统默认程序
async function openTaskFile(task: DownloadTask) {
  if (!task.outPath) return;
  try {
    await invoke("open_file", { path: task.outPath });
  } catch (e) {
    $q.notify({ type: "negative", position: "top", message: String(e) });
  }
}

// 完成卡片的「分享」：移动端调起系统分享面板（Sharesheet）
async function shareTaskFile(task: DownloadTask) {
  if (!task.outPath) return;
  try {
    await invoke("share_file", { path: task.outPath });
  } catch (e) {
    $q.notify({ type: "negative", position: "top", message: String(e) });
  }
}
</script>

<template>
  <q-layout view="hHh lpR fFf" class="wf-bg">
    <AppHeader
      :count="fileNotices.length"
      :name="registeredName"
      :version="appVersion"
      :connected="connected"
      :conn-type-label="connTypeLabel"
      :logged-in="loggedIn"
      @logout="logout"
    />

    <q-page-container>
      <!-- 登录页：首次进入 / 退出登录后显示；二次启动自动填充凭证并连接 -->
      <q-page v-if="!loggedIn" class="wf-page">
        <LoginPage
          v-model:name="nameInput"
          v-model:ticket="serverKeyInput"
          :loading="connecting"
          @submit="submitLogin"
        />
      </q-page>
      <q-page v-else class="wf-page column">
        <!-- 顶部 Tab：文件通知 / 笔记 两个视图切换 -->
        <q-tabs
          v-model="activeTab"
          dense
          align="left"
          class="text-black q-mb-sm"
          active-color="black"
          indicator-color="black"
        >
          <q-tab name="notices" label="Notices" />
          <q-tab name="notes" label="Notes" />
        </q-tabs>

        <template v-if="activeTab === 'notices'">
          <!-- 下载进度：wireframe 描边风格面板；移动端完成卡片保留并提供打开/分享出口 -->
          <DownloadTaskList
            :tasks="downloadTasks"
            :mobile="isMobile"
            @open-file="openTaskFile"
            @share-file="shareTaskFile"
            @dismiss="removeDownloadTask"
          />
          <!-- 文件通知列表：从新到旧 -->
          <NoticeList
            :notices="fileNotices"
            :downloading-tickers="downloadingTickers"
            @open="openDetail"
          />
        </template>

        <!-- 笔记视图：列表渲染 + 增删改 + 手动同步 -->
        <NotesPanel
          v-else
          :notes="notes"
          :syncing="syncing"
          :connected="connected"
          @add="openNewNote"
          @edit="openEditNote"
          @delete="deleteNote"
          @sync="doSync"
        />
      </q-page>
    </q-page-container>

    <!-- ① 详情 / 下载确认弹框 -->
    <DetailDialog
      v-model="detailDialog"
      :selected="selected"
      :downloading="isSelectedDownloading"
      :loading="preparingDownload"
      @download="selected && downloadFile(selected)"
    />

    <!-- ② 笔记新增 / 编辑弹框 -->
    <NoteDialog
      v-model="noteDialog"
      v-model:title="noteTitle"
      v-model:content="noteContent"
      :editing="!!editingNote"
      @submit="submitNote"
    />
  </q-layout>
</template>
