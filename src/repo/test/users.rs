use chrono::{Months, Timelike, Utc};
use serde_json::json;
use sqlx::{Pool, Postgres};
use tokio::join;
use crate::dto::{Code, ExternalUser, PremiumVariant, ServiceRef, ServiceType};
use crate::repo;
use crate::repo::services::Services;
use crate::repo::test::start_postgres;
use crate::repo::users::{UpdateTarget, UserId, UserLink, Users};

const TEST_UID_EXT: i64 = 1234567890;
const TEST_NAME: &str = "kozalo";
const TEST_LOCATION: (f64, f64) = (123.45, 67.890);
const TEST_SERVICE: &str = "SadBot";

#[tokio::test]
async fn test_users() -> anyhow::Result<()> {
    let (_container, db) = start_postgres().await;

    let users = repo::UsersPostgres::new(db.clone());
    let external_id = UserId::External(TEST_UID_EXT);
    let code = "ru".try_into()?;

    assert!(users.get(external_id, None).await?.is_none());

    let service_id = create_service(&db, ServiceType::TelegramBot, TEST_SERVICE).await?;
    let created_user_id = create_user(&users, service_id).await?;

    test_find_in_id_space(&users, service_id, created_user_id).await;
    test_get_created_user(&users, external_id, Some(service_id), created_user_id).await;
    test_update_user(&users, created_user_id, code).await?;
    test_fetch_updated_user(&users, created_user_id, code).await;

    Ok(())
}

/// A user of one Telegram bot is the same user for another bot, but not for a website.
#[tokio::test]
async fn test_shared_telegram_id_space() -> anyhow::Result<()> {
    let (_container, db) = start_postgres().await;
    let users = repo::UsersPostgres::new(db.clone());

    let first_bot = create_service(&db, ServiceType::TelegramBot, "FirstBot").await?;
    let second_bot = create_service(&db, ServiceType::TelegramBot, "SecondBot").await?;
    let website = create_service(&db, ServiceType::Website, "Website").await?;
    let user_id = create_user(&users, first_bot).await?;

    let second_bot_ref = ServiceRef { id: second_bot, service_type: ServiceType::TelegramBot };
    let link = users.find_in_id_space(second_bot_ref, TEST_UID_EXT).await?;
    assert_eq!(link, Some(UserLink { user_id, linked: false }));
    let website_ref = ServiceRef { id: website, service_type: ServiceType::Website };
    assert_eq!(users.find_in_id_space(website_ref, TEST_UID_EXT).await?, None);

    // the second bot sees the user only after it's linked
    assert!(users.get(UserId::External(TEST_UID_EXT), Some(second_bot)).await?.is_none());
    users.link_service(user_id, second_bot, TEST_UID_EXT, None).await?;
    let link = users.find_in_id_space(second_bot_ref, TEST_UID_EXT).await?;
    assert_eq!(link, Some(UserLink { user_id, linked: true }));
    test_get_created_user(&users, UserId::External(TEST_UID_EXT), Some(second_bot), user_id).await;

    let inherited_consent = sqlx::query_scalar!(
            "SELECT info FROM Consents WHERE uid = $1 AND service_id = $2", user_id, second_bot)
        .fetch_one(&db)
        .await?;
    assert_eq!(inherited_consent, Some(json!({"inherited_from_service_id": first_bot})));

    // linking again changes nothing
    users.link_service(user_id, second_bot, TEST_UID_EXT, Some(json!({"other": true}))).await?;
    let consents_count = sqlx::query_scalar!("SELECT count(*) FROM Consents WHERE uid = $1", user_id)
        .fetch_one(&db)
        .await?;
    assert_eq!(consents_count, Some(2));

    Ok(())
}

async fn create_service(db: &Pool<Postgres>, service_type: ServiceType, name: &str) -> anyhow::Result<i32> {
    repo::ServicesPostgres::new(db.clone())
        .create(service_type, name)
        .await
        .map_err(Into::into)
}

async fn create_user(users: &repo::UsersPostgres, service_id: i32) -> anyhow::Result<i64> {
    let external_user = ExternalUser {
        name: Some(TEST_NAME.to_owned()),
        external_id: TEST_UID_EXT,
    };
    users.register(external_user, service_id, json!({"test": true}))
        .await
        .map_err(Into::into)
}

async fn test_find_in_id_space(users: &repo::UsersPostgres, service_id: i32, user_id: i64) {
    let service = ServiceRef { id: service_id, service_type: ServiceType::TelegramBot };
    let link = users.find_in_id_space(service, TEST_UID_EXT)
        .await
        .expect("couldn't look up the user");
    assert_eq!(link, Some(UserLink { user_id, linked: true }));
}

async fn test_get_created_user(
    users: &repo::UsersPostgres,
    external_id: UserId,
    service_id: Option<i32>,
    created_user_id: i64,
) {
    let fetched_user = users.get(external_id, service_id)
        .await.expect("fetched_user must be");
    assert!(fetched_user.is_some());
    let fetched_user = fetched_user.unwrap();
    assert_eq!(fetched_user.id, created_user_id);
    assert_eq!(fetched_user.name, Some(TEST_NAME.to_owned()));
    assert!(fetched_user.language_code.is_none());
    assert!(fetched_user.location.is_none());
    assert!(fetched_user.premium_till.is_none());
}

async fn test_update_user(users: &repo::UsersPostgres, created_user_id: i64, code: Code) -> anyhow::Result<()> {
    let (r1, r2, r3) = join!(
        users.update_value(created_user_id, UpdateTarget::Language(code)),
        users.update_value(created_user_id, TEST_LOCATION.into()),
        users.activate_premium(created_user_id, PremiumVariant::Month)
    );
    r1?; r2?;
    assert!(r3?.is_some());
    Ok(())
}

async fn test_fetch_updated_user(users: &repo::UsersPostgres, created_user_id: i64, code: Code) {
    let fetched_user = users.get(UserId::Internal(created_user_id), None)
        .await
        .expect("couldn't fetch the updated user")
        .expect("updated user must be");
    assert_eq!(fetched_user.language_code, Some(code));
    assert_eq!(fetched_user.location, Some(TEST_LOCATION.into()));

    let now = Utc::now()
        .checked_add_months(Months::new(1))
        .unwrap()
        .with_nanosecond(0);
    let fetched_date = fetched_user.premium_till
        .and_then(|till| till.with_nanosecond(0));
    assert_eq!(fetched_date, now);
}
