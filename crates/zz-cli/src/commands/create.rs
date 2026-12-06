use anyhow::Result;

pub fn resolve_create_package(template: &str) -> String {
    if let Some(rest) = template.strip_prefix('@') {
        if let Some((scope, name)) = rest.split_once('/') {
            if name.starts_with("create-") {
                return format!("@{scope}/{name}");
            }
            return format!("@{scope}/create-{name}");
        }
        return format!("{template}/create-app");
    }
    if template.starts_with("create-") {
        template.to_string()
    } else {
        format!("create-{template}")
    }
}

pub async fn run_create<F, Fut>(template: &str, args: &[String], run_x: F) -> Result<()>
where
    F: FnOnce(String, Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let pkg = resolve_create_package(template);
    run_x(pkg, args.to_vec()).await
}
