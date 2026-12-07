import fluentci/host
import gleam/string

pub fn inheritance_is_opt_in_test() {
  let plan = host.plan([host.task("build", "make", ".")])
  let assert Ok(defaults) = host.compile(plan)
  let assert Ok(inherited) = plan |> host.with_inherited_env(True) |> host.compile
  let assert True = string.contains(defaults, "\"inherit_env\":false")
  let assert True = string.contains(inherited, "\"inherit_env\":true")
  Nil
}
