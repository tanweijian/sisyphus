import { findUser, listUsers, validUsername, createUser, patchUser, resetUserPassword, patsOf, addPat, revokePat, isGlobalAdmin } from './users'
import { uploadUpgradePackage, deleteUpgradePackage, upgradeAllAgents, upgradeOneAgent, listUpgradePackages, findUpgradePackage, SERVER_VERSION } from './agents'
import { insertAudit, queryAudit, getSmtpSettings, saveSmtpSettings, getArtifactTransferSettings, saveArtifactTransferSettings, getInstanceSettings, saveInstanceSettings } from './admin'

export const adminFixtures = {
  hasUser: (username: string) => findUser(username) != null,
  listUsers,
  validUsername,
  createUser,
  patchUser,
  resetUserPassword,
  patsOf,
  addPat,
  revokePat,
  uploadUpgradePackage,
  deleteUpgradePackage,
  upgradeAllAgents,
  upgradeOneAgent,
  listUpgradePackages,
  findUpgradePackage,
  insertAudit,
  queryAudit,
  isGlobalAdmin,
  serverVersion: SERVER_VERSION,
  getSmtpSettings, saveSmtpSettings, getArtifactTransferSettings, saveArtifactTransferSettings, getInstanceSettings, saveInstanceSettings,
}
