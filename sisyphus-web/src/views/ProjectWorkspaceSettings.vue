<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { useRouter } from 'vue-router'
import { NAlert, NButton, NFormItem, NInput, NPopconfirm, NSelect, NSkeleton, useMessage } from 'naive-ui'

import { projectsApi, usersApi } from '@/api/client'
import { describeSubmitError } from '@/api/errors'
import type { MemberAssignment, MemberResponse, MemberRoleDto, ProjectDetailResponse } from '@/api/types'
import { formatDateTime } from '@/utils/format'
import { useAuthStore } from '@/stores/auth'

const props = defineProps<{ project: ProjectDetailResponse; refreshToken?: number }>()
const emit = defineEmits<{ (event: 'project-updated'): void }>()
const { t } = useI18n()
const router = useRouter()
const message = useMessage()
const auth = useAuthStore()
const canManage = computed(() => props.project.effective_role === 'admin')
const isGlobalAdmin = computed(() => auth.user?.isAdmin === true)

const editMode = ref(false)
const scmUrl = ref(props.project.scm_url)
const branch = ref(props.project.default_branch ?? '')
const basicSaving = ref(false)
const basicError = ref('')
const basicSuccess = ref('')

const members = ref<MemberResponse[]>([])
const directory = ref<string[]>([])
const membersLoading = ref(false)
const membersReadFailed = ref(false)
const membersError = ref('')
const directoryLoading = ref(false)
const directoryError = ref('')
const memberSaving = ref(false)
const memberSuccess = ref('')
const newMember = ref('')
const newRole = ref<MemberRoleDto>('viewer')

const username = ref('')
const password = ref('')
const credentialSaving = ref(false)
const credentialTesting = ref(false)
const credentialError = ref('')
const credentialSuccess = ref('')
const deleting = ref(false)
const deleteError = ref('')

const roleOptions = [
  { label: 'viewer', value: 'viewer' },
  { label: 'runner', value: 'runner' },
  { label: 'admin', value: 'admin' },
]
const accessControlReadFailed = computed(() => membersReadFailed.value || directoryError.value !== '')

async function saveBasic(): Promise<void> {
  basicError.value = ''; basicSuccess.value = ''; basicSaving.value = true
  try {
    await projectsApi.update(props.project.name, { scm_url: scmUrl.value.trim(), default_branch: props.project.scm_type === 'git' ? (branch.value.trim() || null) : null })
    basicSuccess.value = t('projects.editSaved')
    editMode.value = false
    emit('project-updated')
  } catch (err) { basicError.value = describeSubmitError(err) }
  finally { basicSaving.value = false }
}

async function loadMembers(): Promise<void> {
  if (!canManage.value) return
  membersLoading.value = true; membersError.value = ''
  try {
    members.value = await projectsApi.listMembers(props.project.name)
    membersReadFailed.value = false
  } catch (err) { membersReadFailed.value = true; membersError.value = describeSubmitError(err) }
  finally { membersLoading.value = false }
}

async function loadDirectory(): Promise<void> {
  if (!canManage.value) return
  directoryLoading.value = true; directoryError.value = ''
  try {
    directory.value = (await usersApi.directory()).map((item) => item.username)
  } catch (err) { directoryError.value = describeSubmitError(err) }
  finally { directoryLoading.value = false }
}

function loadAccessControl(): void {
  // Keep the two reads independent: an unavailable directory must not hide a
  // successfully loaded member list (and vice versa).
  void loadMembers()
  void loadDirectory()
}

async function saveMembers(): Promise<void> {
  membersError.value = ''; memberSuccess.value = ''; memberSaving.value = true
  try {
    const assignments: MemberAssignment[] = members.value.map((item) => ({ username: item.username, role: item.role }))
    if (newMember.value) assignments.push({ username: newMember.value, role: newRole.value })
    members.value = await projectsApi.replaceMembers(props.project.name, assignments)
    newMember.value = ''; memberSuccess.value = t('projects.membersSaved')
    emit('project-updated')
  } catch (err) { membersError.value = describeSubmitError(err) }
  finally { memberSaving.value = false }
}

async function saveCredential(): Promise<void> {
  credentialError.value = ''; credentialSuccess.value = ''; credentialSaving.value = true
  try {
    const request = { username: username.value.trim() || null, password: password.value || null }
    await projectsApi.putScmCredential(props.project.name, request)
    username.value = ''; password.value = ''
    credentialSuccess.value = t(request.username == null && request.password == null
      ? 'projects.credentialCleared'
      : 'projects.credentialSaved')
  } catch (err) { credentialError.value = describeSubmitError(err) }
  finally { credentialSaving.value = false }
}

async function testCredential(): Promise<void> {
  credentialError.value = ''; credentialSuccess.value = ''; credentialTesting.value = true
  try { const result = await projectsApi.testConnection(props.project.name); credentialSuccess.value = result.head ? t('projects.testConnectionOk', { head: result.head }) : t('projects.testConnectionEmpty') }
  catch (err) { credentialError.value = describeSubmitError(err) }
  finally { credentialTesting.value = false }
}

async function deleteProject(): Promise<void> {
  deleting.value = true; deleteError.value = ''
  try {
    const job = await projectsApi.remove(props.project.name)
    message.success(t('projects.deletionQueued'))
    await router.push({ name: 'projects', query: { deletion: String(job.id) } })
  }
  catch (err) { deleteError.value = describeSubmitError(err) }
  finally { deleting.value = false }
}

watch(
  () => [props.project.scm_url, props.project.default_branch] as const,
  ([nextUrl, nextBranch]) => {
    if (!editMode.value) {
      scmUrl.value = nextUrl
      branch.value = nextBranch ?? ''
    }
  },
)
onMounted(loadAccessControl)
watch(() => props.refreshToken, () => { if (props.refreshToken != null) loadAccessControl() })
</script>

<template>
  <div class="workspace-settings" data-testid="project-settings">
    <section class="workspace-card" :aria-label="t('workspace.basicInfo')" data-testid="settings-basic">
      <div class="workspace-card-header"><h3>{{ t('workspace.basicInfo') }}</h3><n-button v-if="canManage && !editMode" quaternary data-testid="settings-basic-edit" @click="editMode = true">{{ t('projects.editProject') }}</n-button></div>
      <n-alert v-if="basicError" type="error" role="alert">{{ basicError }}</n-alert><n-alert v-if="basicSuccess" type="success" role="status">{{ basicSuccess }}</n-alert>
      <div v-if="!editMode" class="settings-grid"><div><span>{{ t('projects.scmType') }}</span><strong>{{ project.scm_type }}</strong></div><div><span>{{ t('projects.scmUrl') }}</span><strong>{{ project.scm_url || t('projects.scmNone') }}</strong></div><div><span>{{ t('projects.metaDefaultBranch') }}</span><strong>{{ project.default_branch || '—' }}</strong></div><div><span>{{ t('projects.metaCreatedAt') }}</span><strong>{{ formatDateTime(project.created_at) }}</strong></div><div><span>{{ t('projects.metaUpdatedAt') }}</span><strong>{{ formatDateTime(project.updated_at) }}</strong></div></div>
      <div v-else class="settings-form"><n-form-item :label="t('projects.scmUrl')"><n-input v-model:value="scmUrl" name="settings-scm-url" /></n-form-item><n-form-item v-if="project.scm_type === 'git'" :label="t('projects.metaDefaultBranch')"><n-input v-model:value="branch" name="settings-default-branch" /></n-form-item><div class="modal-actions"><n-button @click="editMode = false">{{ t('common.cancel') }}</n-button><n-button type="primary" :loading="basicSaving" data-testid="settings-basic-save" @click="saveBasic">{{ t('projects.save') }}</n-button></div></div>
    </section>

    <section v-if="canManage" class="workspace-card" :aria-label="t('workspace.accessControl')" data-testid="settings-members">
      <div class="workspace-card-header"><h3>{{ t('workspace.accessControl') }}</h3></div>
      <n-alert v-if="membersError" type="error" role="alert" data-testid="settings-members-error">{{ membersError }} <button type="button" class="btn-outline" data-testid="settings-members-retry" @click="loadMembers">{{ t('common.retry') }}</button>
      </n-alert>
      <n-alert v-if="directoryError" type="error" role="alert" data-testid="settings-directory-error">{{ directoryError }} <button type="button" class="btn-outline" data-testid="settings-directory-retry" @click="loadDirectory">{{ t('common.retry') }}</button>
      </n-alert>
      <n-alert v-if="memberSuccess" type="success" role="status">{{ memberSuccess }}
      </n-alert>
      <n-skeleton v-if="membersLoading" text :repeat="3" height="36px" />
      <template v-else><div v-for="member in members" :key="member.username" class="member-row" :data-testid="`settings-member-${member.username}`"><span>{{ member.username }}</span><n-select v-model:value="member.role" :options="roleOptions" :disabled="accessControlReadFailed" /><n-button v-if="!accessControlReadFailed" quaternary type="error" :data-testid="`settings-member-remove-${member.username}`" @click="members = members.filter((item) => item.username !== member.username)">{{ t('projects.memberRemove') }}</n-button></div><div v-if="!accessControlReadFailed" class="member-add"><n-select v-model:value="newMember" :options="directory.filter((name) => !members.some((member) => member.username === name)).map((name) => ({ label: name, value: name }))" :placeholder="t('projects.memberSelectPlaceholder')" :loading="directoryLoading" data-testid="settings-member-add" /><n-select v-model:value="newRole" :options="roleOptions" /><n-button type="primary" :loading="memberSaving" data-testid="settings-members-save" @click="saveMembers">{{ t('projects.saveMembers') }}</n-button></div></template>
    </section>

    <section v-if="canManage && project.scm_type !== 'none'" class="workspace-card" :aria-label="t('projects.scmCredTitle')" data-testid="settings-credentials">
      <div class="workspace-card-header"><h3>{{ t('projects.scmCredTitle') }}</h3></div>
      <n-alert v-if="credentialError" type="error" role="alert">{{ credentialError }}
      </n-alert><n-alert v-if="credentialSuccess" type="success" role="status">{{ credentialSuccess }}
      </n-alert><div class="credential-form"><n-form-item :label="t('projects.scmUsername')"><n-input v-model:value="username" name="settings-credential-username" /></n-form-item><n-form-item :label="t('projects.scmPassword')"><n-input v-model:value="password" name="settings-credential-password" type="password" /></n-form-item><div class="modal-actions"><n-button :loading="credentialTesting" data-testid="settings-credential-test" @click="testCredential">{{ t('projects.testConnectionExisting') }}</n-button><n-button type="primary" :loading="credentialSaving" data-testid="settings-credential-save" @click="saveCredential">{{ t('projects.saveScmCredential') }}</n-button></div></div>
    </section>

    <section v-if="isGlobalAdmin" class="workspace-card danger-card" :aria-label="t('projects.dangerZone')" data-testid="settings-danger">
      <div class="workspace-card-header"><h3>{{ t('projects.dangerZone') }}</h3></div><p>{{ t('projects.deleteWarning') }}</p><n-alert v-if="deleteError" type="error" role="alert">{{ deleteError }}
      </n-alert><n-popconfirm :positive-text="t('projects.delete')" :negative-text="t('common.cancel')" @positive-click="deleteProject"><template #trigger><n-button type="error" :loading="deleting" data-testid="settings-delete">{{ t('projects.delete') }}
      </n-button></template>{{ t('projects.deleteConfirm', { name: project.name }) }}</n-popconfirm></section>
  </div>
</template>

<style scoped>
.workspace-settings { display: grid; gap: 14px; }
.workspace-card { border: 1px solid var(--sisy-color-border); border-radius: 10px; background: var(--sisy-color-card); padding: 18px; }
.workspace-card-header { display: flex; align-items: center; justify-content: space-between; gap: 10px; margin-bottom: 12px; }
.workspace-card h3 { margin: 0; font-size: 16px; }
.settings-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 16px; }
.settings-grid div { display: grid; gap: 4px; } .settings-grid span { color: var(--sisy-color-text-3); font-size: 12px; } .settings-grid strong { overflow-wrap: anywhere; }
.settings-form, .credential-form { max-width: 720px; display: grid; gap: 8px; }
.member-row, .member-add { display: grid; grid-template-columns: 1fr 180px auto; gap: 10px; align-items: center; padding: 8px 0; border-bottom: 1px solid var(--sisy-color-border); }
.member-add { margin-top: 10px; border: 0; } .modal-actions { display: flex; justify-content: flex-end; gap: 8px; }
.danger-card { border-color: color-mix(in srgb, var(--sisy-color-danger) 45%, var(--sisy-color-border)); } .danger-card p { color: var(--sisy-color-text-2); }
@media (max-width: 767px) { .settings-grid { grid-template-columns: 1fr; } .member-row, .member-add { grid-template-columns: 1fr; } }
</style>
