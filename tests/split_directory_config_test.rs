use privchat::config::AccountConfig;

#[test]
fn separate_directory_configuration_keeps_secrets_in_environment() {
    let config:AccountConfig=toml::from_str(r#"
        mode = "PLATFORM"
        user_table = "public.user"
        [directory]
        database_url_env = "CASDOOR_DATABASE_URL"
        organization = "example-org"
    "#).unwrap();
    config.validate().unwrap();
    assert_eq!(config.directory.as_ref().unwrap().database_url_env,"CASDOOR_DATABASE_URL");
    let mut missing=config;
    missing.directory.as_mut().unwrap().organization.clear();
    assert!(missing.validate().is_err());
}
