use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "session_cookie",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("session_token"))),
        );
        components.add_security_scheme(
            "api_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-API-Key"))),
        );
        components.add_security_scheme(
            "bearer_token",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .bearer_format("JWT")
                    .build(),
            ),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "ServerBee API",
        description = "ServerBee VPS monitoring probe API. All responses are wrapped in `{\"data\": <value>}`. Errors return `{\"error\": {\"code\": \"...\", \"message\": \"...\"}}`.",
    ),
    modifiers(&SecurityAddon),
    paths(
        // auth
        crate::router::api::auth::login,
        crate::router::api::auth::logout,
        crate::router::api::auth::me,
        crate::router::api::auth::create_api_key,
        crate::router::api::auth::list_api_keys,
        crate::router::api::auth::delete_api_key,
        crate::router::api::auth::change_password,
        crate::router::api::auth::onboarding,
        // 2FA
        crate::router::api::auth::totp_setup,
        crate::router::api::auth::totp_enable,
        crate::router::api::auth::totp_disable,
        crate::router::api::auth::totp_status,
        // OAuth account management
        crate::router::api::auth::list_oauth_accounts,
        crate::router::api::auth::unlink_oauth_account,
        // OAuth flow
        crate::router::api::oauth::list_providers,
        crate::router::api::oauth::oauth_authorize,
        crate::router::api::oauth::oauth_callback,
        // status (public)
        crate::router::api::status::get_config,
        crate::router::api::status::list_servers,
        crate::router::api::status::get_server_detail,
        crate::router::api::status::get_server_metrics,
        crate::router::api::status::get_server_uptime_daily,
        crate::router::api::status::network_overview,
        crate::router::api::status::network_server_detail,
        crate::router::api::status::ip_quality_overview,
        crate::router::api::status::list_incidents,
        crate::router::api::status::list_maintenances,
        // about (public)
        crate::router::api::about::get_about,
        // agent
        crate::router::api::agent::latest_version,
        crate::router::api::agent::register,
        crate::router::api::agent::tailscale_knock,
        crate::router::api::agent::tailscale_knock_wait,
        // servers
        crate::router::api::server::list_servers,
        crate::router::api::server::create_server,
        crate::router::api::server::begin_reenrollment,
        crate::router::api::server::issue_offer_for_unclaimed,
        crate::router::api::server::replace_offer,
        crate::router::api::server::revoke_offer,
        crate::router::api::server::revoke_agent_authority,
        crate::router::api::server::get_agent_authority,
        crate::router::api::server::get_authority_history,
        crate::router::api::server::get_server,
        crate::router::api::server::update_server,
        crate::router::api::server::delete_server,
        crate::router::api::server::batch_delete,
        crate::router::api::server::get_records,
        crate::router::api::server::get_gpu_records,
        crate::router::api::server::trigger_upgrade,
        crate::router::api::server::cleanup_orphaned_servers,
        // server-groups
        crate::router::api::server_group::list_groups,
        crate::router::api::server_group::create_group,
        crate::router::api::server_group::update_group,
        crate::router::api::server_group::delete_group,
        // brand
        crate::router::api::brand::get_brand_config,
        crate::router::api::brand::update_brand_config,
        crate::router::api::brand::upload_logo,
        crate::router::api::brand::upload_favicon,
        crate::router::api::brand::serve_logo,
        crate::router::api::brand::serve_favicon,
        // settings
        crate::router::api::setting::get_settings,
        crate::router::api::setting::update_settings,
        crate::router::api::setting::create_backup,
        crate::router::api::setting::restore_backup,
        // notifications
        crate::router::api::notification::list_notifications,
        crate::router::api::notification::get_notification,
        crate::router::api::notification::create_notification,
        crate::router::api::notification::update_notification,
        crate::router::api::notification::delete_notification,
        crate::router::api::notification::test_notification,
        crate::router::api::notification::list_groups,
        crate::router::api::notification::get_group,
        crate::router::api::notification::create_group,
        crate::router::api::notification::update_group,
        crate::router::api::notification::delete_group,
        // alert-rules
        crate::router::api::alert::list_rules,
        crate::router::api::alert::get_rule,
        crate::router::api::alert::create_rule,
        crate::router::api::alert::update_rule,
        crate::router::api::alert::delete_rule,
        crate::router::api::alert::list_states,
        crate::router::api::alert::list_alert_events,
        crate::router::api::alert::get_alert_event_detail,
        // tasks
        crate::router::api::task::list_tasks,
        crate::router::api::task::create_task,
        crate::router::api::task::get_task,
        crate::router::api::task::update_task,
        crate::router::api::task::delete_task,
        crate::router::api::task::run_task,
        crate::router::api::task::get_task_results,
        // audit
        crate::router::api::audit::list_audit_logs,
        crate::router::api::audit::list_audit_options,
        crate::router::api::audit::clear_audit_logs,
        // users
        crate::router::api::user::list_users,
        crate::router::api::user::get_user,
        crate::router::api::user::create_user,
        crate::router::api::user::update_user,
        crate::router::api::user::delete_user,
        // dashboards
        crate::router::api::dashboard::list_dashboards,
        crate::router::api::dashboard::get_default_dashboard,
        crate::router::api::dashboard::get_dashboard,
        crate::router::api::dashboard::create_dashboard,
        crate::router::api::dashboard::update_dashboard,
        crate::router::api::dashboard::delete_dashboard,
        // widget-modules
        crate::router::api::widget_module::list_modules,
        crate::router::api::widget_module::serve_asset,
        crate::router::api::widget_module::install_widget_module,
        crate::router::api::widget_module::uninstall_module,
        // service-monitors
        crate::router::api::service_monitor::list_monitors,
        crate::router::api::service_monitor::get_monitor,
        crate::router::api::service_monitor::create_monitor,
        crate::router::api::service_monitor::update_monitor,
        crate::router::api::service_monitor::delete_monitor,
        crate::router::api::service_monitor::get_records,
        crate::router::api::service_monitor::trigger_check,
        // status-pages (singleton)
        crate::router::api::status_page::get_status_page,
        crate::router::api::status_page::update_status_page,
        // incidents
        crate::router::api::incident::list_incidents,
        crate::router::api::incident::create_incident,
        crate::router::api::incident::update_incident,
        crate::router::api::incident::delete_incident,
        crate::router::api::incident::add_incident_update,
        // maintenances
        crate::router::api::maintenance_api::list_maintenances,
        crate::router::api::maintenance_api::create_maintenance,
        crate::router::api::maintenance_api::update_maintenance,
        crate::router::api::maintenance_api::delete_maintenance,
        // rate-limit
        crate::router::api::rate_limit::list_rate_limits,
        crate::router::api::rate_limit::reset_rate_limit,
        // ping-tasks
        crate::router::api::ping::list_tasks,
        crate::router::api::ping::get_task,
        crate::router::api::ping::create_task,
        crate::router::api::ping::update_task,
        crate::router::api::ping::delete_task,
        crate::router::api::ping::get_records,
        // uptime
        crate::router::api::uptime::get_uptime_daily,
        crate::router::api::uptime::get_uptime_daily_batch,
        // traceroute
        crate::router::api::traceroute::trigger_traceroute,
        crate::router::api::traceroute::get_traceroute_snapshot,
        crate::router::api::traceroute::list_traceroute_records,
        crate::router::api::traceroute::delete_traceroute_record,
        crate::router::api::traceroute::clear_traceroute_history,
        // traffic
        crate::router::api::traffic::get_traffic,
        crate::router::api::traffic::get_traffic_overview,
        crate::router::api::traffic::get_traffic_overview_daily,
        crate::router::api::traffic::get_traffic_server_daily,
        crate::router::api::traffic::get_traffic_cycle,
        // cost
        crate::router::api::cost::get_cost_overview,
        crate::router::api::cost::get_server_cost_insights,
        // mobile-auth
        crate::router::api::mobile::mobile_login,
        crate::router::api::mobile::mobile_refresh,
        crate::router::api::mobile::mobile_revoke,
        crate::router::api::mobile::mobile_recover,
        crate::router::api::mobile::mobile_logout,
        crate::router::api::mobile::list_devices,
        crate::router::api::mobile::revoke_device,
        crate::router::api::mobile::generate_pair_code,
        crate::router::api::mobile::mobile_pair_redeem,
        crate::router::api::mobile::push_register,
        crate::router::api::mobile::push_unregister,
        crate::router::api::mobile_push::settings,
        crate::router::api::mobile_push::save_preferences,
        crate::router::api::mobile_push::encrypted_register,
        crate::router::api::mobile_push::test_notification,
        crate::router::api::mobile_push::test_status,
        // files
        crate::router::api::file::list_files,
        crate::router::api::file::stat_file,
        crate::router::api::file::read_file,
        crate::router::api::file::download_file,
        crate::router::api::file::list_transfers,
        crate::router::api::file::write_file,
        crate::router::api::file::delete_file,
        crate::router::api::file::mkdir,
        crate::router::api::file::move_file,
        crate::router::api::file::start_download,
        crate::router::api::file::upload_file,
        crate::router::api::file::cancel_transfer,
        // security
        crate::router::api::security::list_events,
        crate::router::api::security::get_event,
        crate::router::api::security::stats,
        crate::router::api::security::delete_event,
        // firewall
        crate::router::api::firewall::list_blocks,
        crate::router::api::firewall::get_block,
        crate::router::api::firewall::create_block,
        crate::router::api::firewall::delete_block,
        crate::router::api::firewall::stats,
        // geoip
        crate::router::api::geoip::geoip_status,
        crate::router::api::geoip::geoip_download,
        // asn
        crate::router::api::asn::asn_status,
        crate::router::api::asn::asn_download,
        // ip-quality
        crate::router::api::ip_quality::list_services,
        crate::router::api::ip_quality::create_service,
        crate::router::api::ip_quality::update_service,
        crate::router::api::ip_quality::delete_service,
        crate::router::api::ip_quality::get_settings,
        crate::router::api::ip_quality::update_settings,
        crate::router::api::ip_quality::get_overview,
        crate::router::api::ip_quality::get_server_summary,
        crate::router::api::ip_quality::list_events,
        crate::router::api::ip_quality::check_server,
        // tailscale
        crate::router::api::tailscale::get_server_tailscale_status,
        crate::router::api::tailscale::get_tailnet_overview,
        crate::router::api::tailscale::get_tailscale_config,
        crate::router::api::tailscale::update_tailscale_config,
        crate::router::api::tailscale::test_tailscale_config,
        crate::router::api::tailscale::get_local_tailscale_status,
        crate::router::api::tailscale::start_local_tailscale_login,
        crate::router::api::tailscale::configure_local_tailscale_serve,
        crate::router::api::tailscale::generate_tailscale_bare_metal_script,
        crate::router::api::tailscale::create_tailscale_companion_pairing,
        crate::router::api::tailscale::list_tailscale_discoveries,
        crate::router::api::tailscale::approve_tailscale_discovery,
        crate::router::api::tailscale::batch_approve_tailscale_discoveries,
        crate::router::api::tailscale::reject_tailscale_discovery,
        crate::router::api::tailscale::start_tailscale_ssh_deploy,
        crate::router::api::tailscale::get_tailscale_ssh_deploy,
        crate::router::api::tailscale::stream_tailscale_ssh_deploy,
        crate::router::api::tailscale::cancel_tailscale_ssh_deploy,
    ),
    components(
        schemas(
            // error
            crate::error::ErrorBody,
            crate::error::ErrorDetail,
            // auth
            crate::router::api::auth::LoginRequest,
            crate::router::api::auth::LoginResponse,
            crate::router::api::auth::MeResponse,
            crate::router::api::auth::CreateApiKeyRequest,
            crate::router::api::auth::ApiKeyResponse,
            crate::router::api::auth::ChangePasswordRequest,
            crate::router::api::auth::OnboardingRequest,
            // 2FA
            crate::router::api::auth::TotpSetupResponse,
            crate::router::api::auth::TotpVerifyRequest,
            crate::router::api::auth::TotpDisableRequest,
            crate::router::api::auth::TotpStatusResponse,
            // OAuth
            crate::entity::oauth_account::Model,
            crate::router::api::oauth::OAuthProvidersResponse,
            // agent
            crate::service::upgrade_release::LatestAgentVersionResponse,
            crate::router::api::agent::RegisterRequest,
            crate::router::api::agent::RegisterResponse,
            crate::service::renewal::DeadlineOrigin,
            crate::service::renewal::RenewalProjection,
            crate::service::renewal::RenewalInput,
            // servers
            crate::router::api::server::ServerResponse,
            crate::router::api::server::TemporaryGrantDto,
            serverbee_common::types::OutstandingEnrollmentSummary,
            serverbee_common::types::AgentAuthorityStatus,
            serverbee_common::types::AgentAuthorityStateSummary,
            crate::router::api::server::CreateServerRequest,
            crate::router::api::server::CreateServerResponse,
            crate::router::api::server::ReenrollmentModeRequest,
            crate::router::api::server::ReenrollmentRequest,
            crate::router::api::server::IssueOfferRequest,
            crate::router::api::server::EnrollmentOfferResponse,
            crate::router::api::server::RevokeOfferResponse,
            crate::router::api::server::RevokeAuthorityResponse,
            crate::router::api::server::AuthorityEventResponse,
            crate::router::api::server::EnrollmentIssueResponse,
            crate::router::api::server::BatchDeleteRequest,
            crate::router::api::server::BatchDeleteResponse,
            crate::router::api::server::UpgradeRequest,
            crate::router::api::server::CleanupResponse,
            crate::service::server::UpdateServerInput,
            // server-groups
            crate::router::api::server_group::CreateGroupRequest,
            crate::router::api::server_group::UpdateGroupRequest,
            // brand
            crate::router::api::brand::BrandConfig,
            crate::router::api::brand::UploadResponse,
            // settings
            crate::router::api::setting::SystemSettings,
            // notifications
            crate::service::notification::CreateNotification,
            crate::service::notification::UpdateNotification,
            crate::service::notification::CreateNotificationGroup,
            crate::service::notification::UpdateNotificationGroup,
            // alert-rules
            crate::service::alert::AlertRuleItem,
            crate::service::alert::CreateAlertRule,
            crate::service::alert::UpdateAlertRule,
            crate::service::alert::AlertStateResponse,
            crate::service::alert::AlertEventResponse,
            crate::router::api::alert::AlertEventDetailResponse,
            // tasks
            crate::service::task_scheduler::CreateTaskRequest,
            crate::service::task_scheduler::UpdateTaskRequest,
            crate::router::api::task::TaskResponse,
            // dashboards
            crate::entity::dashboard::Model,
            crate::entity::dashboard_widget::Model,
            crate::service::dashboard::DashboardWithWidgets,
            crate::service::dashboard::CreateDashboardInput,
            crate::service::dashboard::UpdateDashboardInput,
            crate::service::dashboard::WidgetInput,
            // widget-modules
            crate::service::widget_module::service::WidgetModuleListEntry,
            // service-monitors
            crate::service::service_monitor::CreateServiceMonitor,
            crate::service::service_monitor::UpdateServiceMonitor,
            crate::entity::service_monitor::Model,
            crate::entity::service_monitor_record::Model,
            crate::router::api::service_monitor::MonitorWithRecord,
            // ping-tasks
            crate::service::ping::CreatePingTask,
            crate::service::ping::UpdatePingTask,
            // public status surface
            crate::service::public_status::PublicStatusConfig,
            crate::service::public_status::PublicServerSummary,
            crate::service::public_status::PublicServerDetail,
            crate::service::public_status::PublicMetricsSummary,
            crate::service::public_status::PublicMetricsPoint,
            crate::service::public_status::PublicMetricsRangeQuery,
            crate::service::public_status::PublicNetworkOverview,
            crate::service::public_status::PublicNetworkServerDetail,
            crate::service::public_status::PublicIpQualityOverview,
            crate::service::public_status::PublicIpQualityEntry,
            crate::service::public_status::PublicIpQualitySnapshot,
            crate::service::public_status::PublicIpQualityServiceMeta,
            crate::service::public_status::PublicUnlockResult,
            crate::service::public_status::PublicIncident,
            crate::service::public_status::PublicIncidentUpdate,
            crate::service::public_status::PublicMaintenance,
            crate::router::api::status::PublicIncidentsResponse,
            // about
            crate::router::api::about::AboutInfo,
            // audit
            crate::router::api::audit::AuditLogEntry,
            crate::router::api::audit::AuditListResponse,
            crate::router::api::audit::AuditUserOption,
            crate::router::api::audit::AuditOptionsResponse,
            crate::router::api::audit::AuditClearResponse,
            // users
            crate::service::user::UserResponse,
            crate::service::user::CreateUserInput,
            crate::service::user::UpdateUserInput,
            // status-pages (singleton)
            crate::service::status_page::UpdateStatusPage,
            crate::entity::status_page::Model,
            // incidents
            crate::service::incident::CreateIncident,
            crate::service::incident::UpdateIncident,
            crate::service::incident::CreateIncidentUpdate,
            crate::entity::incident::Model,
            crate::entity::incident_update::Model,
            // maintenances
            crate::service::maintenance::CreateMaintenance,
            crate::service::maintenance::UpdateMaintenance,
            crate::entity::maintenance::Model,
            // rate-limit
            crate::router::api::rate_limit::RateLimitScope,
            crate::router::api::rate_limit::RateLimitEntryDto,
            crate::router::api::rate_limit::RateLimitListResponse,
            crate::router::api::rate_limit::RateLimitResetRequest,
            crate::router::api::rate_limit::RateLimitResetResponse,
            // uptime
            crate::entity::uptime_daily::Model,
            crate::service::uptime::UptimeDailyEntry,
            // entity models used as responses
            crate::entity::server_group::Model,
            crate::entity::notification::Model,
            crate::entity::notification_group::Model,
            crate::entity::alert_rule::Model,
            crate::entity::ping_task::Model,
            crate::entity::ping_record::Model,
            crate::entity::record::Model,
            crate::entity::record_hourly::Model,
            crate::entity::gpu_record::Model,
            crate::entity::task_result::Model,
            // traffic
            crate::router::api::traffic::TrafficResponse,
            crate::router::api::traffic::CycleResponse,
            crate::service::traffic::TrafficPrediction,
            crate::service::traffic::DailyTraffic,
            crate::service::traffic::HourlyTraffic,
            crate::service::traffic::ServerTrafficOverview,
            crate::service::traffic::CycleTraffic,
            // cost
            crate::service::cost::CostOverviewResponse,
            crate::service::cost::CurrencyCostSummary,
            crate::service::cost::ServerCostOverview,
            crate::service::cost::ServerCostInsights,
            crate::service::cost::ResourceValue,
            crate::service::cost::CostInvalidReason,
            crate::service::cost::CostAdvisory,
            // mobile-auth
            crate::router::api::mobile::MobileLoginRequest,
            crate::router::api::mobile::MobileRefreshRequest,
            crate::router::api::mobile::MobileRevokeRequest,
            crate::router::api::mobile::MobileRecoveryRequest,
            crate::service::mobile_auth_recovery::MobileRecoveryResponse,
            crate::service::mobile_auth_recovery::MobileRecoveryOutcome,
            crate::service::mobile_auth_recovery::MobileRecoveryCandidate,
            crate::router::api::mobile::MobilePairRedeemRequest,
            crate::router::api::mobile::MobilePairCodeResponse,
            crate::router::api::mobile::MobileDeviceResponse,
            crate::router::api::mobile::PushRegisterRequest,
            crate::router::api::mobile_push::PushPreferences,
            crate::router::api::mobile_push::PushPreferencesRequest,
            crate::router::api::mobile_push::PushRegistrationRequest,
            crate::router::api::mobile_push::PushSetupResponse,
            crate::router::api::mobile_push::TestPushRequest,
            crate::router::api::mobile_push::TestPushResponse,
            crate::router::api::mobile_push::TestPushOutcome,
            crate::service::mobile_auth::MobileTokenResponse,
            crate::service::mobile_auth::MobileUserResponse,
            // files
            serverbee_common::types::FileEntry,
            serverbee_common::types::FileType,
            crate::router::api::file::ListFilesRequest,
            crate::router::api::file::ListFilesResponse,
            crate::router::api::file::StatRequest,
            crate::router::api::file::StatResponse,
            crate::router::api::file::ReadRequest,
            crate::router::api::file::ReadResponse,
            crate::router::api::file::WriteRequest,
            crate::router::api::file::DeleteRequest,
            crate::router::api::file::MkdirRequest,
            crate::router::api::file::MoveRequest,
            crate::router::api::file::DownloadRequest,
            crate::router::api::file::DownloadResponse,
            crate::router::api::file::SuccessResponse,
            crate::router::api::file::TransfersResponse,
            crate::service::file_transfer::TransferInfo,
            // traceroute
            crate::router::api::traceroute::TriggerTracerouteRequest,
            crate::router::api::traceroute::TriggerTracerouteResponse,
            crate::router::api::traceroute::ClearedResponse,
            crate::service::traceroute::TracerouteRecordSummary,
            crate::service::traceroute::TracerouteSnapshotResponse,
            serverbee_common::types::TracerouteHop,
            serverbee_common::protocol::TraceProtocol,
            serverbee_common::protocol::RecordedProtocol,
            // security
            crate::router::api::security::SecurityEventDto,
            crate::router::api::security::SecurityEventList,
            crate::router::api::security::StatsBucket,
            // firewall
            crate::router::api::firewall::CreateBlockReq,
            crate::router::api::firewall::BlockListItem,
            crate::router::api::firewall::ListResp,
            crate::router::api::firewall::StatsResp,
            // geoip
            crate::router::api::geoip::GeoIpStatus,
            crate::router::api::geoip::GeoIpDownloadResponse,
            // asn
            crate::router::api::asn::AsnStatus,
            crate::router::api::asn::AsnDownloadResponse,
            // ip-quality
            crate::service::ip_quality::CreateCustomServiceInput,
            crate::service::ip_quality::UpdateServiceInput,
            crate::service::ip_quality::IpQualitySettingDto,
            crate::service::ip_quality::ServerIpQualityData,
            crate::service::ip_quality::UnlockResultDto,
            crate::service::ip_quality::UnlockEventDto,
            // tailscale
            crate::router::api::tailscale::ServerTailscaleStatusResponse,
            serverbee_common::tailscale_types::TailscaleNodeSummary,
            serverbee_common::tailscale_types::TailscalePeerInfo,
            serverbee_common::tailscale_types::TailscaleStatusReport,
            crate::service::tailscale_control::TailnetDeviceItem,
            crate::service::tailscale_control::TailnetOverviewResponse,
            crate::service::tailscale_control::TailscaleAdminConfigResponse,
            crate::service::tailscale_control::UpdateTailscaleConfigRequest,
            crate::service::tailscale_control::TestTailscaleConfigRequest,
            crate::service::tailscale_control::TailscaleConnectionTestResponse,
            crate::service::tailscale_discovery::LocalTailscaleSelfNode,
            crate::service::tailscale_discovery::LocalTailscaleStatusResponse,
            crate::service::tailscale_discovery::LocalTailscaleLoginRequest,
            crate::service::tailscale_discovery::LocalTailscaleLoginResponse,
            crate::service::tailscale_discovery::ConfigureLocalTailscaleServeRequest,
            crate::service::tailscale_discovery::ConfigureLocalTailscaleServeResponse,
            crate::service::tailscale_discovery::GenerateBareMetalScriptRequest,
            crate::service::tailscale_discovery::GenerateBareMetalScriptResponse,
            crate::service::tailscale_discovery::TailscaleCompanionPairingResponse,
            crate::service::tailscale_discovery::TailscaleKnockRequest,
            crate::service::tailscale_discovery::TailscaleKnockResponse,
            crate::service::tailscale_discovery::TailscaleKnockWaitResponse,
            crate::service::tailscale_discovery::TailscaleDiscoveryItem,
            crate::service::tailscale_discovery::TailscaleDiscoveryListResponse,
            crate::service::tailscale_discovery::ApproveTailscaleKnockRequest,
            crate::service::tailscale_discovery::ApproveTailscaleKnockResponse,
            crate::service::tailscale_discovery::BatchApproveTailscaleKnocksRequest,
            crate::service::tailscale_discovery::BatchApproveFailure,
            crate::service::tailscale_discovery::BatchApproveTailscaleKnocksResponse,
            crate::service::tailscale_discovery::RejectTailscaleKnockRequest,
            crate::service::tailscale_discovery::RejectTailscaleKnockResponse,
            crate::service::tailscale_ssh_deploy::StartTailscaleSshDeployRequest,
            crate::service::tailscale_ssh_deploy::StartTailscaleSshDeployResponse,
            crate::service::tailscale_ssh_deploy::SshDeployLogLine,
            crate::service::tailscale_ssh_deploy::TailscaleSshDeployJobResponse,
            crate::service::tailscale_ssh_deploy::CancelTailscaleSshDeployResponse,
        ),
    ),
    tags(
        (name = "auth", description = "Authentication & API keys"),
        (name = "mobile-auth", description = "Mobile authentication & device management"),
        (name = "2fa", description = "Two-factor authentication (TOTP)"),
        (name = "oauth", description = "OAuth login & account linking"),
        (name = "agent", description = "Agent registration"),
        (name = "servers", description = "Server management"),
        (name = "server-groups", description = "Server group management"),
        (name = "brand", description = "Custom branding (logo, favicon, site title)"),
        (name = "settings", description = "System settings"),
        (name = "notifications", description = "Notification channels"),
        (name = "notification-groups", description = "Notification groups"),
        (name = "alert-rules", description = "Alert rules"),
        (name = "status", description = "Public server status page"),
        (name = "status-pages", description = "Status page management & public view"),
        (name = "incidents", description = "Incident management"),
        (name = "maintenances", description = "Maintenance window management"),
        (name = "rate-limit", description = "In-memory per-IP rate limit inspection & manual reset (admin only)"),
        (name = "audit", description = "Audit logs (admin only)"),
        (name = "users", description = "User management (admin only)"),
        (name = "tasks", description = "Remote command execution"),
        (name = "dashboards", description = "Custom dashboard management"),
        (name = "widget-modules", description = "Custom widget module registry & asset serving"),
        (name = "service-monitors", description = "Server-side service monitoring (SSL/DNS/HTTP/TCP/WHOIS)"),
        (name = "ping-tasks", description = "Ping probe tasks"),
        (name = "traceroute", description = "Traceroute diagnostics"),
        (name = "traffic", description = "Traffic statistics & billing cycle overview"),
        (name = "cost", description = "VPS cost insights and advisories"),
        (name = "uptime", description = "Uptime statistics"),
        (name = "files", description = "File management"),
        (name = "security", description = "Security events (SSH brute force, port scans, new IP logins)"),
        (name = "firewall", description = "Firewall blocklist (manual & auto-blocked IPs/CIDRs)"),
        (name = "ip-quality", description = "IP quality: service unlock detection + IP metadata & risk scoring"),
        (name = "geoip", description = "GeoIP MMDB database management (DB-IP Lite Country)"),
        (name = "asn", description = "ASN MMDB database management for traceroute enrichment (DB-IP Lite ASN)"),
        (name = "tailscale", description = "Tailscale & Headscale host observability and control-plane integration"),
    ),
    security(
        ("session_cookie" = []),
        ("api_key" = []),
        ("bearer_token" = []),
    ),
)]
pub struct ApiDoc;

#[cfg(test)]
mod tests {
    use super::ApiDoc;
    use utoipa::OpenApi;

    #[test]
    fn dashboard_schemas_do_not_collide_under_model() {
        let doc = serde_json::to_value(ApiDoc::openapi()).expect("serialize OpenAPI doc");
        let schemas = doc["components"]["schemas"]
            .as_object()
            .expect("components.schemas object");

        assert!(
            !schemas.contains_key("Model"),
            "entity Model structs must declare #[schema(as = ...)] to avoid colliding under 'Model'"
        );

        let dashboard = schemas
            .get("Dashboard")
            .expect("Dashboard schema must exist");
        let dashboard_props = dashboard["properties"]
            .as_object()
            .expect("Dashboard properties");
        assert!(dashboard_props.contains_key("name"));
        assert!(dashboard_props.contains_key("is_default"));
        assert!(dashboard_props.contains_key("updated_at"));
        assert!(!dashboard_props.contains_key("dashboard_id"));
        assert!(!dashboard_props.contains_key("widget_type"));

        let widget = schemas
            .get("DashboardWidget")
            .expect("DashboardWidget schema must exist");
        let widget_props = widget["properties"]
            .as_object()
            .expect("DashboardWidget properties");
        assert!(widget_props.contains_key("dashboard_id"));
        assert!(widget_props.contains_key("widget_type"));
        assert!(widget_props.contains_key("grid_x"));
        assert!(widget_props.contains_key("grid_y"));
        assert!(widget_props.contains_key("grid_w"));
        assert!(widget_props.contains_key("grid_h"));

        let with_widgets = schemas
            .get("DashboardWithWidgets")
            .expect("DashboardWithWidgets schema must exist");
        let all_of = with_widgets["allOf"]
            .as_array()
            .expect("DashboardWithWidgets must flatten Dashboard via allOf");
        assert!(
            all_of
                .iter()
                .any(|item| item.get("$ref").and_then(|v| v.as_str())
                    == Some("#/components/schemas/Dashboard")),
            "DashboardWithWidgets must reference Dashboard, got {all_of:?}"
        );
        let widgets_prop = all_of
            .iter()
            .find_map(|item| item.get("properties").and_then(|p| p.get("widgets")))
            .expect("DashboardWithWidgets must declare widgets property");
        assert_eq!(
            widgets_prop["items"]["$ref"].as_str(),
            Some("#/components/schemas/DashboardWidget")
        );

        assert_eq!(
            doc["paths"]["/api/dashboards"]["get"]["responses"]["200"]["content"]
                ["application/json"]["schema"]["items"]["$ref"]
                .as_str(),
            Some("#/components/schemas/Dashboard")
        );
        assert_eq!(
            doc["paths"]["/api/dashboards"]["post"]["responses"]["200"]["content"]
                ["application/json"]["schema"]["$ref"]
                .as_str(),
            Some("#/components/schemas/Dashboard")
        );
    }
}
