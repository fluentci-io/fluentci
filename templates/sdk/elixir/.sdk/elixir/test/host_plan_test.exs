defmodule FluentCI.HostPlanTest do
  use ExUnit.Case, async: true
  alias FluentCI.Host

  test "environment inheritance is opt-in" do
    plan = Host.plan([Host.task("build", "make", ".")])
    assert {:ok, default} = Host.compile(plan)
    assert {:ok, inherited} = plan |> Host.inherit_env(true) |> Host.compile()
    assert JSON.decode!(default)["inherit_env"] == false
    assert JSON.decode!(inherited)["inherit_env"] == true
  end

  test "a package provider can use the engine's default backend" do
    plan = Host.plan([Host.install("tools", %{manager: "homebrew"}, ["jq"], ".")])
    assert {:ok, wire} = Host.compile(plan)
    [task] = JSON.decode!(wire)["tasks"]
    assert task["package_install"]["provider"] == %{"manager" => "homebrew"}
  end
end
