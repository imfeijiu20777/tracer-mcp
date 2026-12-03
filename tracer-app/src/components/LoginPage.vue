<script setup lang="ts">
// 登录页：账号 + ticket（服务端公钥）输入，首次进入 / 退出登录后显示；
// 凭证保存在 SQLite（user_ticket），二次启动自动填充并连接
const name = defineModel<string>("name", { required: true });
const ticket = defineModel<string>("ticket", { required: true });
defineProps<{ loading: boolean }>();
defineEmits<{ (e: "submit"): void }>();
</script>

<template>
  <div class="wf-login">
    <q-card class="wf-dialog">
      <q-card-section>
        <div class="wf-dialog-title">Login</div>
        <div class="wf-dialog-sub">
          Enter your account and the server ticket. They are saved locally and
          pre-filled on next launch.
        </div>
      </q-card-section>
      <q-card-section>
        <q-input
          v-model="name"
          filled
          dense
          bg-color="grey-4"
          label="account"
          class="wf-input q-mb-sm"
        />
        <q-input
          v-model="ticket"
          filled
          bg-color="grey-4"
          label="ticket (server public key)"
          type="textarea"
          class="wf-input wf-ticket-input"
        />
      </q-card-section>
      <q-card-actions align="right">
        <q-btn
          label="Connect"
          color="black"
          text-color="white"
          unelevated
          :loading="loading"
          @click="$emit('submit')"
        />
      </q-card-actions>
    </q-card>
  </div>
</template>
