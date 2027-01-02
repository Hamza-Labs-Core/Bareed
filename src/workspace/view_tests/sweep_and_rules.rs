use super::*;

fn setup_account_view(provider: &str, google: bool, gmail: bool, bridge: bool) -> View {
    let inbox_id = if provider == "proton-native" { "0" } else { "Inbox" };
    let mk = |subj: &str, from: &str, dt: &str, mid: &str| {
        let mut m = message(subj, from, dt, mid, "");
        m["folder"] = json!(inbox_id);
        m
    };
    let mut v = View::new(
        false,
        &[
            ("m1", mk("Deal 1", "promo@shop.test", "2026-12-10T09:00:00Z", "<1@x>")),
            ("m2", mk("Deal 2", "promo@shop.test", "2026-12-15T09:00:00Z", "<2@x>")),
            ("m3", mk("Deal 3", "other@shop.test", "2026-12-19T09:00:00Z", "<3@x>")),
        ],
    );
    let folders = if provider == "proton-native" {
        vec![
            ("0".into(), "Inbox".into(), "inbox".into(), false),
            ("3".into(), "Trash".into(), "trash".into(), false),
            ("6".into(), "Archive".into(), "archive".into(), false),
            ("4".into(), "Spam".into(), "junk".into(), false),
            ("fld-proj".into(), "Projects/2026".into(), "".into(), false),
        ]
    } else {
        vec![
            ("Inbox".into(), "Inbox".into(), "inbox".into(), false),
            ("Inbox/Projects".into(), "Inbox/Projects".into(), "".into(), false),
            ("Inbox/Projects/2026".into(), "Inbox/Projects/2026".into(), "".into(), false),
            ("Trash".into(), "Trash".into(), "trash".into(), false),
            ("Archive".into(), "Archive".into(), "archive".into(), false),
        ]
    };
    let folder_json: Vec<Value> = folders
        .iter()
        .map(|(id, name, role, virt)| json!({"id":id,"name":name,"role":role,"virtual":virt}))
        .collect();
    let mut cfg = json!({
        "id": "a",
        "email": "alice@example.test",
        "provider": provider,
        "google": google,
        "bridge": bridge,
        "folders": folder_json,
    });
    if gmail {
        cfg["imapHost"] = json!("imap.gmail.com");
    }
    if google {
        cfg["oauth"] = json!({"provider": "google", "accessToken": "test"});
    }
    v.store.save_config("a", &cfg).unwrap();
    v.w.folder = inbox_id.into();
    let a = &mut v.w.accounts[0];
    a.provider = provider.into();
    a.google = google;
    a.gmail = gmail;
    a.bridge = bridge;
    a.folders = folders;
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::Detail);
    v
}

#[test]
fn sweep_tabs_and_labels_for_every_provider_and_tab_memory() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    for (provider, google, gmail, bridge, expected_label) in [
        ("outlook", false, false, false, Some("Outlook")),
        ("imap", true, true, false, Some("Gmail")),
        ("proton-native", false, false, false, Some("Proton")),
        ("imap", false, false, false, Some("Server")),
        ("proton", false, false, true, None),
        ("imap", false, true, false, None),
        ("sample", false, false, false, None),
    ] {
        let mut v = setup_account_view(provider, google, gmail, bridge);
        v.command("Sweep").unwrap();
        assert_eq!(v.ui.get_form().as_str(), "Sweep");
        assert_eq!(
            v.ui.get_sweep_has_server(),
            expected_label.is_some(),
            "provider={provider} google={google} gmail={gmail} bridge={bridge}"
        );
        if let Some(lbl) = expected_label {
            assert_eq!(v.ui.get_sweep_server_label().as_str(), lbl);
            assert_eq!(v.ui.get_sweep_tab().as_str(), "server", "default tab is server for {lbl}");
            // Verify Outlook's exact 4 options in order.
            let opts: Vec<String> = v
                .ui
                .get_sweep_server_options()
                .iter()
                .map(|s| crate::bidi::strip_bidi_controls(&s))
                .collect();
            assert_eq!(
                opts,
                [
                    "Move all messages from the Inbox folder",
                    "Move all messages from the Inbox folder and any future messages",
                    "Always keep the latest message and move the rest from the Inbox folder",
                    "Always move messages older than 10 days from the Inbox folder",
                ]
            );
            assert_eq!(v.ui.get_sweep_server_option(), 0);

            // Switch to Local tab -> remembers per-account tab on reopen.
            v.w.sweep_change("tab", "local", &v.ui);
            assert_eq!(v.ui.get_sweep_tab().as_str(), "local");
            assert!(v.w.take_pending_sweep_tab_save().is_some());
            v.w.close_form(&v.ui);

            v.command("Sweep").unwrap();
            assert_eq!(v.ui.get_sweep_tab().as_str(), "local", "must remember last tab for account");
        } else {
            assert_eq!(v.ui.get_sweep_tab().as_str(), "local");
        }
        v.w.close_form(&v.ui);
    }

    // IMAP without ManageSieve hides Server tab once server returns unsupported.
    let mut v = setup_account_view("imap", false, false, false);
    v.command("Sweep").unwrap();
    assert!(v.ui.get_sweep_has_server());
    v.w.server_result("a", Ok(json!({"unsupported": true})), &v.ui);
    assert!(!v.ui.get_sweep_has_server(), "unsupported ManageSieve must hide Server tab");
    assert_eq!(v.ui.get_sweep_tab().as_str(), "local");
}

#[test]
fn sweep_server_fallback_consent_and_local_tab_preview_and_duplicate_offer() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("outlook", false, false, false);
    // Pick m2 (promo@shop.test, which has 2 messages m1 and m2 in Inbox).
    let m2_idx = v.w.entries.iter().position(|e| e.id == "m2").unwrap();
    v.w.pick(m2_idx, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.command("Sweep").unwrap();

    // Selecting "Always keep the latest message" shows plain-sentence fallback and "Save locally".
    v.w.sweep_change("server-option", "2", &v.ui);
    assert!(v.ui.get_sweep_server_fallback());
    assert!(v.ui.get_sweep_server_note().contains("can't keep this rule running on its own"));
    let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
    assert_eq!(actions, ["Cancel", "Save locally"]);

    // "Customize in Local tab" switches to Local tab pre-filled with keep-latest 1 and Now+future.
    v.w.sweep_change("customize-local", "", &v.ui);
    assert_eq!(v.ui.get_sweep_tab().as_str(), "local");
    assert_eq!(v.ui.get_sweep_keep_mode().as_str(), "keep-latest");
    assert_eq!(v.ui.get_sweep_keep_n().as_str(), "1");

    // Live preview count updates when widening to domain.
    let prev_req = v.w.take_pending_sweep_preview().unwrap();
    let prev_res = crate::jobs::execute(&v.store, "a", prev_req).unwrap();
    v.w.finish_sweep_preview(prev_res, &v.ui);
    assert_eq!(v.ui.get_sweep_preview().as_str(), "This moves 1 message now.");

    v.w.sweep_change("match-domain", "true", &v.ui);
    let prev_req2 = v.w.take_pending_sweep_preview().unwrap();
    let prev_res2 = crate::jobs::execute(&v.store, "a", prev_req2).unwrap();
    v.w.finish_sweep_preview(prev_res2, &v.ui);
    assert_eq!(v.ui.get_sweep_preview().as_str(), "This moves 2 messages now.");

    // Submit creates the local rule; sweeping same sender+domain again offers duplicate update.
    let job = v.w.submit("Sweep", &v.ui).unwrap().unwrap();
    crate::jobs::execute(&v.store, "a", job).unwrap();
    v.w.close_form(&v.ui);

    // Re-ingest one message and reopen Sweep to test duplicate-update offer.
    v.store
        .ingest("a", "m4", message("Deal 4", "promo@shop.test", "2026-12-21T09:00:00Z", "<4@x>", ""), &[])
        .unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    v.command("Sweep").unwrap();
    v.w.sweep_change("tab", "local", &v.ui);
    v.w.sweep_change("match-domain", "true", &v.ui);
    v.w.sweep_change("when", "future", &v.ui);
    let dup_req = v.w.take_pending_sweep_preview().unwrap();
    let dup_res = crate::jobs::execute(&v.store, "a", dup_req).unwrap();
    v.w.finish_sweep_preview(dup_res, &v.ui);
    assert!(
        v.ui.get_sweep_dup_notice().contains("A Sweep rule already exists"),
        "expected duplicate notice: {}",
        v.ui.get_sweep_dup_notice()
    );
    assert!(v.ui.get_sweep_update_existing());
    let upd_job = v.w.submit("Sweep", &v.ui).unwrap().unwrap();
    assert!(upd_job["body"]["updateRuleId"].is_string());
    v.w.close_form(&v.ui);

    // Consent missing on Gmail Server tab shows Reconnect button.
    let mut gm = setup_account_view("imap", true, true, false);
    gm.w.server
        .last_errors
        .insert("a".into(), (crate::server_rules::CONSENT.into(), true));
    gm.command("Sweep").unwrap();
    gm.w.sweep_change("server-option", "1", &gm.ui);
    assert!(gm.ui.get_sweep_needs_consent());
    let gm_actions: Vec<String> = gm.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
    assert_eq!(gm_actions, ["Cancel", "Reconnect"]);
}

#[test]
fn edit_sweep_rule_and_enhanced_local_rule_editor_features() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("outlook", false, false, false);

    // Save a legacy-format Sweep rule directly and confirm Rules Edit opens it cleanly (no refusal).
    let rid = v
        .store
        .save_item(
            "a",
            "Rules",
            json!({
                "name": "Sweep: promo@shop.test (Keep latest)",
                "enabled": true,
                "sweep": {
                    "sender": "promo@shop.test",
                    "folder": "Inbox",
                    "destination": "Trash",
                    "scope": "Keep latest",
                    "always": true,
                },
                "mode": "all",
                "stop": false,
                "exceptions": [],
                "conditions": [{"field": "sender", "op": "equals", "value": "promo@shop.test"}],
                "actions": [{"type": "move", "value": "Trash"}],
            }),
        )
        .unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);
    let idx = v.w.entries.iter().position(|e| e.id == rid).unwrap();
    let sub_plain = crate::bidi::strip_bidi_controls(&v.w.entries[idx].subtitle);
    assert!(sub_plain.contains("alice@example.test"));
    assert!(sub_plain.contains("Applies to: Inbox"));
    v.w.pick(idx, &v.ui).unwrap();
    v.run(Lane::Detail);

    // Reading pane shows Account and Applies to.
    let when_items: Vec<String> = v
        .ui
        .get_rule_when()
        .iter()
        .map(|s| crate::bidi::strip_bidi_controls(&s))
        .collect();
    assert!(when_items.iter().any(|w| w.contains("Account: alice@example.test")), "{when_items:?}");
    assert!(when_items.iter().any(|w| w.contains("Applies to: Inbox")), "{when_items:?}");

    // Edit the Sweep rule -> must succeed (refusal removed!), show account label, pattern help, stop & run-now checkboxes.
    v.command("Edit").unwrap();
    assert_eq!(v.ui.get_form().as_str(), "Edit rule");
    assert_eq!(
        crate::bidi::strip_bidi_controls(&v.ui.get_rule_editor_account()),
        "Account: alice@example.test"
    );
    assert!(!v.ui.get_rule_pattern_help().is_empty());
    assert!(v.ui.get_rule_stop_visible());
    assert!(v.ui.get_rule_run_now_visible());
    assert!(v.ui.get_rule_subfolders_visible());

    // Change to regex + Stop processing more rules + Include subfolders + Run rule now -> Test rule shows matches.
    let idx_of = |w: &Workspace, k: &str| w.fields.iter().position(|f| f.key == k).unwrap();
    let field_i = idx_of(&v.w, "Match field");
    v.w.edit_field(field_i, "subject".into(), &v.ui);
    let match_i = idx_of(&v.w, "Match type");
    v.w.edit_field(match_i, "regex".into(), &v.ui);
    assert!(v.ui.get_rule_pattern_help().contains("regular expression"));
    let pat_i = idx_of(&v.w, "Pattern");
    v.w.edit_field(pat_i, "deal\\s+[12]".into(), &v.ui);
    let keep_i = idx_of(&v.w, "What to keep");
    v.w.edit_field(keep_i, "all".into(), &v.ui);
    v.ui.set_rule_stop(true);
    v.ui.set_rule_include_subfolders(true);
    v.ui.set_rule_run_now(true);

    let test_req = v.w.submit("Test rule", &v.ui).unwrap().unwrap();
    assert_eq!(test_req["op"], "local-rule-preview");
    let test_res = crate::jobs::execute(&v.store, "a", test_req).unwrap();
    v.w.finish_local_rule_preview(test_res, &v.ui);
    assert!(v.ui.get_rule_preview_open());
    assert_eq!(v.ui.get_rule_preview_summary().as_str(), "This rule matches 2 messages now.");
    assert_eq!(v.ui.get_rule_preview_items().row_count(), 2);

    // Expanding a Trash-moving rule to include subfolders requires explicit deletion confirmation.
    assert!(
        v.w.submit("Save", &v.ui).is_err(),
        "expanding a Trash-moving rule to subfolders must require deletion confirmation"
    );
    let confirm_i = idx_of(&v.w, "Confirm deletion by this rule");
    v.w.edit_field(confirm_i, "Yes".into(), &v.ui);

    // Save + Run now saves the migrated rule with stop=true and includeSubfolders=true and executes it.
    let save_req = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(save_req["op"], "rule");
    assert_eq!(save_req["runNow"], true);
    assert_eq!(save_req["body"]["stop"], true);
    assert_eq!(save_req["body"]["includeSubfolders"], true);
    let save_res = crate::jobs::execute(&v.store, "a", save_req).unwrap();
    assert_eq!(save_res["matched"], 2);
    assert_eq!(save_res["undoable"], true);
    v.w.close_form(&v.ui);

    // Refresh Rules -> reading pane shows Stop processing more rules and including subfolders.
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    let idx = v.w.entries.iter().position(|e| e.id == rid).unwrap();
    assert!(v.w.entries[idx].preview.contains("Stop processing more rules"));
    v.w.pick(idx, &v.ui).unwrap();
    v.run(Lane::Detail);
    let do_items: Vec<String> = v.ui.get_rule_do().iter().map(|s| s.to_string()).collect();
    assert!(do_items.iter().any(|d| d.contains("Stop processing more rules")), "{do_items:?}");
    let when_after: Vec<String> = v.ui.get_rule_when().iter().map(|s| s.to_string()).collect();
    assert!(when_after.iter().any(|w| w.contains("including subfolders")), "{when_after:?}");

    // "Run rule now" action on a rule opens the dialog with folder, Include subfolders, All/Read/Unread, and live preview.
    v.command("Run rule now").unwrap();
    assert_eq!(v.ui.get_form().as_str(), "Run rule now");
    let run_prev = v.w.take_pending_local_rule_preview().unwrap();
    let run_prev_res = crate::jobs::execute(&v.store, "a", run_prev).unwrap();
    v.w.finish_local_rule_preview(run_prev_res, &v.ui);
    assert!(v.ui.get_form_message().contains("matches"));
    let run_req = v.w.submit("Run now", &v.ui).unwrap().unwrap();
    assert_eq!(run_req["op"], "run-rule-now");
    assert_eq!(run_req["body"]["includeSubfolders"], true);
}

#[test]
fn multi_account_local_rules_grouping_searchable_combo_and_arabic_rtl() {
    let mut v = setup_account_view("outlook", false, false, false);
    // Add second account with its own local rule.
    v.store
        .save_config(
            "b",
            &json!({
                "id": "b",
                "email": "bob@work.test",
                "provider": "imap",
                "folders": [
                    {"id": "Inbox", "name": "Inbox", "role": "inbox"},
                    {"id": "Inbox/Projects/2026", "name": "Inbox/Projects/2026", "role": ""},
                    {"id": "Archive", "name": "Archive", "role": "archive"},
                ]
            }),
        )
        .unwrap();
    v.store
        .save_item(
            "a",
            "Rules",
            json!({"id":"ra","name":"Alice rule","enabled":true,"folder":"Inbox","conditions":[{"field":"subject","op":"contains","value":"a"}],"actions":[{"type":"flag"}]}),
        )
        .unwrap();
    v.store
        .save_item(
            "b",
            "Rules",
            json!({"id":"rb","name":"Bob rule","enabled":true,"folder":"Inbox/Projects/2026","conditions":[{"field":"subject","op":"contains","value":"b"}],"actions":[{"type":"mark read"}]}),
        )
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);

    // Multi-account grouping: separate Bareed rules headers for alice@example.test and bob@work.test.
    let sources: Vec<String> = v
        .ui
        .get_rule_sources()
        .iter()
        .map(|r| r.title.to_string())
        .collect();
    assert!(
        sources.iter().any(|s| s.contains("alice@example.test") && s.contains("Bareed rules")),
        "{sources:?}"
    );
    assert!(
        sources.iter().any(|s| s.contains("bob@work.test") && s.contains("Bareed rules")),
        "{sources:?}"
    );
    let bob_row = v.w.entries.iter().find(|e| e.id == "rb").unwrap();
    assert!(bob_row.subtitle.contains("bob@work.test"), "{}", bob_row.subtitle);
    assert!(bob_row.subtitle.contains("Inbox › Projects › 2026"), "{}", bob_row.subtitle);

    // SearchableCombo filtering works in English AND Arabic via Slint callback.
    let en_choices = model(vec![
        SharedString::from("Inbox"),
        SharedString::from("Inbox › Projects › 2026"),
        SharedString::from("Archive"),
    ]);
    let en_keys = model(vec![
        SharedString::from("Inbox"),
        SharedString::from("Inbox/Projects/2026"),
        SharedString::from("Archive"),
    ]);
    let hits: Vec<i32> = v
        .ui
        .invoke_filter_choices(en_choices, en_keys, "2026".into())
        .iter()
        .collect();
    assert_eq!(hits, [1]);

    // Arabic mode: localized labels, RTL folder separator ‹, and Arabic + English combo filtering.
    let _ar = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let ar_path = crate::rules::format_folder_path("Inbox/Projects/2026", "Inbox/Projects/2026", "");
    assert!(ar_path.contains("البريد الوارد") && ar_path.contains(" ‹ "), "{ar_path}");
    let ar_choices = model(vec![
        SharedString::from(ar_path.clone()),
        SharedString::from("الأرشيف"),
    ]);
    let ar_keys = model(vec![
        SharedString::from("Inbox/Projects/2026"),
        SharedString::from("Archive"),
    ]);
    let ar_hits_ar: Vec<i32> = v
        .ui
        .invoke_filter_choices(ar_choices.clone(), ar_keys.clone(), "البريد".into())
        .iter()
        .collect();
    assert_eq!(ar_hits_ar, [0]);
    let ar_hits_en: Vec<i32> = v
        .ui
        .invoke_filter_choices(ar_choices, ar_keys, "archive".into())
        .iter()
        .collect();
    assert_eq!(ar_hits_en, [1]);

    // Arabic Sweep dialog renders localized options and preview.
    v.command("Mail").unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    v.command("Sweep").unwrap();
    assert!(v.ui.get_form_title().contains("تنظيف"));
    let ar_opts: Vec<String> = v
        .ui
        .get_sweep_server_options()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(crate::bidi::has_rtl(&ar_opts[0]), "{ar_opts:?}");
    assert!(crate::bidi::has_rtl(&ar_opts[3]), "{ar_opts:?}");
}

#[test]
fn review_renaming_a_rule_keeps_its_other_conditions_and_actions() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("imap", false, false, false);
    v.store.save_item("a", "Rules", json!({"id":"two","name":"Two","enabled":true,"mode":"all","stop":false,"exceptions":[],
        "conditions":[{"field":"sender","op":"contains","value":"shop.test"},{"field":"subject","op":"contains","value":"receipt"}],
        "actions":[{"type":"move","value":"Trash"},{"type":"flag"}]})).unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);
    let i = v.w.entries.iter().position(|e| e.title == "Two").unwrap();
    v.w.pick(i, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.command("Edit").unwrap();
    v.w.edit_field(0, "Renamed".into(), &v.ui);
    let req = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!((req["body"]["conditions"].as_array().unwrap().len(), req["body"]["actions"].as_array().unwrap().len()), (2, 2));
}

#[test]
fn review_proton_server_sweep_names_the_nested_folder_path() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("proton-native", false, false, false);
    v.command("Sweep").unwrap();
    v.w.sweep_change("server-option", "1", &v.ui);
    v.w.sweep_change("server-dest", "fld-proj", &v.ui);
    let req = v.w.submit("Sweep", &v.ui).unwrap().unwrap();
    assert!(val(&req, "/change/patch/Sieve").contains("fileinto \"Projects/2026\""));
}

/// Opens the editor on `rule`, saved in the store.
fn edit_rule(v: &mut View, rule: Value) {
    let name = val(&rule, "/name");
    v.store.save_item("a", "Rules", rule).unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);
    let i = v.w.entries.iter().position(|e| e.title == name).unwrap();
    v.w.pick(i, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.command("Edit").unwrap();
}
fn field_at(v: &View, key: &str) -> usize {
    v.w.fields.iter().position(|f| f.key == key).unwrap()
}

#[test]
fn saving_a_rule_unchanged_changes_nothing_and_says_what_the_form_leaves_out() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    for rule in [
        // No folder, any of its conditions, exceptions, several actions.
        json!({"id":"1","name":"Any","enabled":true,"mode":"any","stop":true,"custom":{"kept":1},
            "exceptions":[{"field":"subject","op":"contains","value":"refund"}],
            "conditions":[{"field":"sender","op":"contains","value":"shop.test"},{"field":"importance","op":"equals","value":"high"}],
            "actions":[{"type":"categorize","value":"Blue"},{"type":"move","value":"Trash"},{"type":"flag"}]}),
        // Folders that are gone, both amounts to keep.
        json!({"id":"2","name":"Gone","enabled":true,"mode":"all","stop":false,"exceptions":[],"folder":"was-here","includeSubfolders":true,
            "conditions":[{"field":"age","op":"older than","value":"9"},{"field":"sender","op":"equals","value":"p@shop.test"},
                {"field":"keepLatest","op":"keep","value":"3"}],
            "actions":[{"type":"move","value":"was-there"}]}),
        json!({"id":"3","name":"Everywhere","enabled":true,"mode":"all","stop":false,"exceptions":[],"folder":"*","includeSubfolders":true,
            "conditions":[{"field":"from a later version","op":"equals","value":"c"}],"actions":[{"type":"mark read"},{"type":"move","value":"Trash"}]}),
    ] {
        let mut v = setup_account_view("imap", false, false, false);
        edit_rule(&mut v, rule.clone());
        let shown = v.ui.get_form_message().to_string();
        if rule["id"] == "1" {
            for part in ["refund", "high", "flag", "stay when you save"] {
                assert!(shown.contains(part), "{part}");
            }
        }
        let req = v.w.submit("Save", &v.ui).unwrap().unwrap();
        for key in ["name", "mode", "stop", "custom", "exceptions", "folder", "includeSubfolders", "conditions", "actions"] {
            assert_eq!(req["body"][key], rule[key], "{key} of rule {}", rule["id"]);
        }
    }
}

#[test]
fn changing_one_part_of_a_rule_keeps_the_others() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("imap", false, false, false);
    edit_rule(&mut v, json!({"id":"1","name":"Two","enabled":true,"mode":"all","stop":false,"exceptions":[],
        "conditions":[{"field":"sender","op":"contains","value":"shop.test"},{"field":"subject","op":"contains","value":"receipt"}],
        "actions":[{"type":"move","value":"Trash"},{"type":"flag"}]}));
    assert_eq!(v.w.fields[field_at(&v, "Apply to")].value, "Any folder");
    v.w.edit_field(3, "store.test".into(), &v.ui);
    v.w.edit_field(4, "mark read".into(), &v.ui);
    let keep = field_at(&v, "What to keep");
    v.w.edit_field(keep, "older-than".into(), &v.ui);
    // Going over old mail is for a folder, and the form shows which.
    assert_eq!(v.w.fields[field_at(&v, "Apply to")].value, "Inbox");
    let req = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(req["body"]["conditions"], json!([{"field":"sender","op":"contains","value":"store.test"},
        {"field":"subject","op":"contains","value":"receipt"},{"field":"age","op":"older than","value":"10"}]));
    assert_eq!(req["body"]["actions"], json!([{"type":"mark read"},{"type":"flag"}]));
}

#[test]
fn review_combo_arrows_and_enter_pick() {
    use slint::platform::{Key, WindowEvent};
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("imap", false, false, false);
    v.ui.window().set_size(slint::LogicalSize::new(1280.0, 900.0));
    v.ui.show().unwrap();
    let _ = v.command("Rules");
    v.run(Lane::List);
    v.command("New").unwrap();
    let picked = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let p = picked.clone();
    v.ui.on_change_field(move |i, k| p.borrow_mut().push((i, k.to_string())));
    v.ui.set_open_combo_id("field-2".into());
    slint::platform::update_timers_and_animations();
    let _ = v.ui.window().take_snapshot();
    let key = |t: slint::SharedString| {
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: t });
    };
    key("e".into());
    key("q".into());
    key(Key::Return.into());
    assert_eq!(*picked.borrow(), [(2, "equals".to_owned())], "open={}", v.ui.get_open_combo_id());
}

/// Every key that moves in the list works while the text field has the focus,
/// in English and in Arabic.
#[test]
fn the_searchable_list_is_worked_by_the_keys_while_typing() {
    use slint::platform::{Key, WindowEvent};
    for (lang, typed) in [(crate::i18n::Lang::En, "wit"), (crate::i18n::Lang::Ar, "")] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = setup_account_view("imap", false, false, false);
        v.ui.window().set_size(slint::LogicalSize::new(1280.0, 900.0));
        v.ui.show().unwrap();
        let _ = v.command("Rules");
        v.run(Lane::List);
        v.command("New").unwrap();
        let picked = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
        let p = picked.clone();
        v.ui.on_change_field(move |_, k| p.borrow_mut().push(k.to_string()));
        let settle = || {
            slint::platform::update_timers_and_animations();
            let _ = v.ui.window().take_snapshot();
        };
        let press = |keys: &[slint::SharedString]| {
            v.ui.set_open_combo_id("field-2".into());
            settle();
            for t in keys {
                v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
                v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: t.clone() });
                settle();
            }
            v.ui.set_open_combo_id("".into());
            settle();
            picked.borrow_mut().drain(..).collect::<Vec<_>>()
        };
        let key = |k: Key| -> slint::SharedString { k.into() };
        let (down, up, enter) = (key(Key::DownArrow), key(Key::UpArrow), key(Key::Return));
        assert_eq!(press(&[key(Key::End), enter.clone()]), ["regex"]);
        assert_eq!(press(&[key(Key::End), key(Key::Home), enter.clone()]), ["wildcard"]);
        assert_eq!(press(&[down.clone(), down.clone(), up.clone(), enter.clone()]), ["contains"]);
        assert_eq!(press(&[up.clone(), enter.clone()]), ["wildcard"], "it stops at the ends");
        assert_eq!(press(&[key(Key::End), down.clone(), enter.clone()]), ["regex"]);
        // "starts with" and "ends with" are the ones left.
        let mut keys: Vec<slint::SharedString> = typed.chars().map(|c| c.to_string().into()).collect();
        if !keys.is_empty() {
            keys.extend([down.clone(), enter.clone()]);
            assert_eq!(press(&keys), ["ends with"]);
        }
        v.ui.set_open_combo_id("field-2".into());
        settle();
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: key(Key::Escape) });
        settle();
        assert_eq!(v.ui.get_open_combo_id(), "");
        assert_eq!(v.ui.get_form(), "New rule", "only the list closes");
    }
}

#[test]
fn review_picking_another_accounts_rule_keeps_mail_consistent() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = setup_account_view("outlook", false, false, false);
    v.store.save_config("b", &json!({"id":"b","email":"bob@work.test","provider":"imap","folders":[{"id":"BOX-B","name":"Inbox","role":"inbox"}]})).unwrap();
    v.store.save_item("b", "Rules", json!({"id":"rb","name":"Bob rule","enabled":true,"conditions":[{"field":"subject","op":"contains","value":"b"}],"actions":[{"type":"flag"}]})).unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);
    let i = v.w.entries.iter().position(|e| e.title == "Bob rule").unwrap();
    v.w.pick(i, &v.ui).unwrap();
    v.command("Mail").unwrap();
    let folder = v.w.folder.clone();
    assert!(v.w.current().folders.iter().any(|f| f.0 == folder), "the folder shown belongs to the account shown");
}

#[path = "floating_picker.rs"]
mod floating_picker;
#[path = "window_size.rs"]
mod window_size;

#[test]
fn local_editor_multiple_rows_preview_save_and_deletion_confirmation() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = setup_account_view("imap", false, false, false);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.command("New").unwrap();
        v.w.edit_field(0, "Receipts ١٢".into(), &v.ui);
        v.w.edit_field(3, "*invoice*".into(), &v.ui);
        for (label, kind, pattern) in [
            ("Condition", "to", "me@example.test"),
            ("Exception", "header", "X-Test: skip"),
            ("Exception", "subject", "refund"),
            ("Additional action", "pin", ""),
            ("Additional action", "set importance", "high"),
        ] {
            let i = field_at(&v, "Add to rule");
            v.w.edit_field(i, label.into(), &v.ui);
            assert_eq!(v.w.fields[i].key, label);
            assert!(!v.w.fields[i].label.is_empty());
            v.w.edit_field(i, kind.into(), &v.ui);
            if !pattern.is_empty() {
                v.w.edit_field(
                    i + if label == "Additional action" { 1 } else { 2 },
                    pattern.into(),
                    &v.ui,
                );
            }
        }
        v.ui.set_rule_stop(true);
        let preview = v.w.submit("Test rule", &v.ui).unwrap().unwrap();
        let saved = v.w.submit("Save", &v.ui).unwrap().unwrap();
        assert_eq!(saved["body"], preview["body"]);
        let rule = &saved["body"];
        assert_eq!(rule["stop"], true);
        assert_eq!(rule["conditions"][1]["value"], "me@example.test");
        assert_eq!(rule["exceptions"][1]["value"], "refund");
        assert_eq!(
            rule["actions"],
            json!([{"type":"mark read"},{"type":"pin"},{"type":"set importance","value":"high"}])
        );
        let i = field_at(&v, "Exception");
        v.w.edit_field(i, "Remove entry".into(), &v.ui);
        v.w.edit_field(4, "permanently delete".into(), &v.ui);
        assert!(v.w.submit("Save", &v.ui).is_err());
        let i = field_at(&v, "Confirm deletion by this rule");
        v.w.edit_field(i, "Yes".into(), &v.ui);
        let saved = v.w.submit("Save", &v.ui).unwrap().unwrap();
        assert_eq!(saved["body"]["actions"][0]["purgeAfterMove"], true);
        assert_eq!(saved["body"]["exceptions"].as_array().unwrap().len(), 1);
    }
}
