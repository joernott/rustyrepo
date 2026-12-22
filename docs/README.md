# Rustyrepo documentation

The same documentation is built into the program: in the web UI under
**Documentation**, and behind the **?** next to the headlines.

## [Administration guide](admin-guide/00.Overview.md)

Installation, configuration, daily operations, troubleshooting.

- [1. Concepts](admin-guide/01.Concepts.md)
- [2. Installation](admin-guide/02.Installation.md)
- [3. File layout and the systemd unit](admin-guide/03.File-layout-and-the-systemd-unit.md)
- [4. Initialisation](admin-guide/04.Initialisation.md)
- [5. Configuration (/etc/rustyrepo/conf.d)](admin-guide/05.Configuration.md)
- [6. Remotes, repositories and signing keys](admin-guide/06.Remotes-repositories-and-signing-keys.md)
- [7. Day-to-day operations](admin-guide/07.Day-to-day-operations.md)
- [8. Scheduler and maintenance](admin-guide/08.Scheduler-and-maintenance.md)
- [9. Monitoring](admin-guide/09.Monitoring.md)
- [10. Logging](admin-guide/10.Logging.md)
- [11. Backup and restore](admin-guide/11.Backup-and-restore.md)
- [12. Upgrades](admin-guide/12.Upgrades.md)
- [13. Performance](admin-guide/13.Performance.md)
- [14. Troubleshooting](admin-guide/14.Troubleshooting.md)
- [15. Air-gapped environments](admin-guide/15.Air-gapped-environments.md)
- [16. Release monitors](admin-guide/16.Release-monitors.md)

## [Vendor repositories](vendor-repositories/00.Overview.md)

Mirroring repositories that need a login or give partial access.

- [Procedure](vendor-repositories/01.Procedure.md)
- [Signing key](vendor-repositories/02.Signing-key.md)
- [Defining the remote](vendor-repositories/03.Defining-the-remote.md)
- [Strategy prune](vendor-repositories/04.Strategy-prune.md)
- [Strategy rebuild](vendor-repositories/05.Strategy-rebuild.md)
- [Checking the result](vendor-repositories/06.Checking-the-result.md)
- [Publishing](vendor-repositories/07.Publishing.md)
- [Client configuration](vendor-repositories/08.Client-configuration.md)
- [Key rotation](vendor-repositories/09.Key-rotation.md)
- [Troubleshooting](vendor-repositories/10.Troubleshooting.md)

## [Authentication](auth/00.Overview.md)

Roles, the root account, LDAP, OIDC, API tokens.

- [Identities](auth/01.Identities.md)
- [Roles](auth/02.Roles.md)
- [Common settings](auth/03.Common-settings.md)
- [The break-glass account root](auth/04.The-break-glass-account-root.md)
- [LDAP](auth/05.LDAP.md)
- [OIDC](auth/06.OIDC.md)
- [API tokens](auth/07.API-tokens.md)
- [Web UI sessions](auth/08.Web-UI-sessions.md)
- [Basic auth on the content listener](auth/09.Basic-auth-on-the-content-listener.md)
- [Checking a configuration](auth/10.Checking-a-configuration.md)

## [Security notes](security/00.Overview.md)

Threat model, TLS, keys, hardening.

- [Threat model](security/01.Threat-model.md)
- [Listeners](security/02.Listeners.md)
- [TLS](security/03.TLS.md)
- [The master key and secrets at rest](security/04.The-master-key-and-secrets-at-rest.md)
- [Signing keys](security/05.Signing-keys.md)
- [Upstream verification](security/06.Upstream-verification.md)
- [Hostile upstreams](security/07.Hostile-upstreams.md)
- [Limits and timeouts](security/08.Limits-and-timeouts.md)
- [Admin capabilities](security/09.Admin-capabilities.md)
- [Audit and logs](security/10.Audit-and-logs.md)
- [Running unprivileged](security/11.Running-unprivileged.md)
- [Crypto stack](security/12.Crypto-stack.md)
- [Fuzzing](security/13.Fuzzing.md)
- [Dependencies and licences](security/14.Dependencies-and-licences.md)
- [Reporting vulnerabilities](security/15.Reporting-vulnerabilities.md)

## [Migration](migration/00.Overview.md)

Coming from reposync, createrepo_c, debmirror, apt-mirror or rsync.

- [1. Approach](migration/01.Approach.md)
- [2. From dnf reposync](migration/02.From-dnf-reposync.md)
- [3. From createrepo_c](migration/03.From-createrepo_c.md)
- [4. From debmirror](migration/04.From-debmirror.md)
- [5. From apt-mirror](migration/05.From-apt-mirror.md)
- [6. From rsync cron scripts](migration/06.From-rsync-cron-scripts.md)
- [7. Importing existing trees](migration/07.Importing-existing-trees.md)
- [8. Running side by side](migration/08.Running-side-by-side.md)
- [9. Switching clients](migration/09.Switching-clients.md)
- [10. Decommissioning](migration/10.Decommissioning.md)

## [REST API](api/00.Overview.md)

Endpoints, authentication, examples.

- [Authentication](api/01.Authentication.md)
- [Roles](api/02.Roles.md)
- [Requests and responses](api/03.Requests-and-responses.md)
- [Jobs](api/04.Jobs.md)
- [Endpoints](api/05.Endpoints.md)
- [Examples](api/06.Examples.md)

## Design documents

- [Concept](concept.md): goals, architecture and decisions
- [Implementation plan](implementation-plan.md): phases and their exit criteria
