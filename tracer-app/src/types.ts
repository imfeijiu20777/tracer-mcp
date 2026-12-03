// 前后端共享的数据结构定义

// ---- 后端返回的数据结构（serde 外部标签序列化）----
// Payload::FileNotice { filename, ticker, size } => { "FileNotice": { ... } }
export interface FileNotice {
  filename: string;
  ticker: string;
  size: number;
}

export type RawPayload =
  | { FileNotice: FileNotice }
  | { Message: [string] }
  | { Name: [string] }
  | { File: { filename: string; key: string } }
  | { NoteNotice: NoteNoticePayload }
  | { Unknown: [string] };

export type DownloadStatus = "downloading" | "finished" | "failed";

export interface DownloadTask {
  id: string;
  filename: string;
  ticker: string;
  size: number;
  downloaded: number;
  status: DownloadStatus;
  error?: string;
  // 后端解析出的最终落盘路径（移动端为 app 数据目录 downloads/ 下的默认路径），
  // 供完成卡片的「打开 / 分享」入口使用
  outPath?: string;
}

// ---- 后端下载事件载荷 ----
export interface DownloadProgressPayload {
  task_id: string;
  downloaded: number;
}

export interface DownloadFinishedPayload {
  task_id: string;
  size: number;
}

export interface DownloadFailedPayload {
  task_id: string;
  error: string;
}

// ---- 笔记（与后端 ZNote 同构）----
export interface ZNote {
  id: number;
  owner: string;
  title: string | null;
  content: string;
  created_at: number | null;
  hash: string;
  updated_at: number | null;
  deleted: boolean;
}

// ---- 笔记投递通知事件载荷 ----
export interface NoteNoticePayload {
  id: number;
  title: string;
}

// ---- 登录凭证（SQLite user_ticket 单行表，替代环境变量）----
export interface UserTicket {
  name: string;
  ticket: string;
}
