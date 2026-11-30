use crate::dto::{Service, ServiceRegistrationStatus, ServiceType};
use crate::auth::generate_token;
use crate::repo;
use crate::repo::services::Services;
use crate::repo::test::start_postgres;

const TEST_NAME: &str = "SadBot";

#[tokio::test]
async fn test_services() -> anyhow::Result<()> {
    let (_container, db) = start_postgres().await;
    let services = repo::ServicesPostgres::new(db);

    let service = Service {
        name: TEST_NAME.to_owned(),
        service_type: ServiceType::TelegramBot,
    };

    assert!(services.get_id(&service).await?.is_none());

    let created_id = services.create(ServiceType::TelegramBot, TEST_NAME).await?;
    let fetched_id = services.get_id(&service).await?.expect("fetched_id must be");
    let fetched_cached_id = services.get_id(&service).await?.expect("fetched_cached_id must be");

    assert_eq!(created_id, fetched_id);
    assert_eq!(created_id, fetched_cached_id);

    Ok(())
}

/// Every Rust variant must have its value in the `service_type` enum of the database.
#[tokio::test]
async fn test_all_service_types_are_stored() -> anyhow::Result<()> {
    let (_container, db) = start_postgres().await;
    let services = repo::ServicesPostgres::new(db);

    for service_type in [ServiceType::TelegramBot, ServiceType::TelegramChannel, ServiceType::Website,
                         ServiceType::Application, ServiceType::ApplicationAndroid, ServiceType::ApplicationIos,
                         ServiceType::ApplicationDesktop, ServiceType::ApplicationBackend] {
        let name = format!("{service_type:?}");
        let id = services.create(service_type, &name).await?;
        let service = Service { name, service_type };
        assert_eq!(services.get_id(&service).await?, Some(id), "{service_type:?}");
    }
    Ok(())
}

#[tokio::test]
async fn test_service_registration() -> anyhow::Result<()> {
    let (_container, db) = start_postgres().await;
    let services = repo::ServicesPostgres::new(db);

    let legacy = Service { name: TEST_NAME.to_owned(), service_type: ServiceType::TelegramBot };
    let legacy_id = services.create(legacy.service_type, &legacy.name).await?;

    // an unowned service is claimed by the first tenant
    let (_, first_hash) = generate_token();
    assert_eq!(services.register(&legacy, "kozalo", &first_hash).await?, ServiceRegistrationStatus::Claimed);
    let identity = services.find_by_token_hash(&first_hash).await?.expect("the token must work");
    assert_eq!((identity.id, identity.tenant_id.as_str()), (legacy_id, "kozalo"));

    // the owner rotates the token: the old one stops working at once, even though it was cached
    let (_, second_hash) = generate_token();
    assert_eq!(services.register(&legacy, "kozalo", &second_hash).await?, ServiceRegistrationStatus::Rotated);
    assert!(services.find_by_token_hash(&first_hash).await?.is_none());
    assert!(services.find_by_token_hash(&second_hash).await?.is_some());

    // another tenant can't take the service over
    let (_, third_hash) = generate_token();
    assert_eq!(services.register(&legacy, "stranger", &third_hash).await?, ServiceRegistrationStatus::Forbidden);
    assert!(services.find_by_token_hash(&third_hash).await?.is_none());

    // a new service is created with its token
    let new_service = Service { name: "NewBot".to_owned(), service_type: ServiceType::TelegramBot };
    assert_eq!(services.register(&new_service, "stranger", &third_hash).await?, ServiceRegistrationStatus::Created);
    let identity = services.find_by_token_hash(&third_hash).await?.expect("the token must work");
    assert_eq!(identity.name, "NewBot");

    Ok(())
}
