#![allow(async_fn_in_trait)]

#[cfg(feature = "macros")]
mod code_first {
    use growler::{object, resolve, Ctx, ExecError, GrowlType};

    #[derive(GrowlType)]
    #[growl(object)]
    struct Pet {
        id: i64,
        name: String,
    }

    #[allow(dead_code)]
    struct Store;

    #[resolve(object = "Pet")]
    impl PetResolve for Store {
        async fn rename(
            &mut self,
            _ctx: &Ctx<'_>,
            parent: i64,
            #[growl(default = 1)] times: i64,
        ) -> Result<Pet, ExecError> {
            let _ = (self, parent, times);
            Ok(Pet {
                id: 1,
                name: "n".into(),
            })
        }
    }

    #[test]
    fn object_fragment_names_fields() {
        assert!(Pet::GROWL_TYPE.contains("object Pet"));
        assert!(Pet::GROWL_TYPE.contains("id: int"));
        assert!(Pet::GROWL_TYPE.contains("name: string"));
    }

    #[derive(GrowlType)]
    #[growl(object)]
    struct Animal {
        id: i64,
    }

    #[object]
    impl Animal {
        async fn nick(&self, _ctx: &Ctx<'_>) -> Result<String, ExecError> {
            let _ = self.id;
            Ok("n".into())
        }
    }

    #[test]
    fn object_method_is_a_field() {
        assert!(matches!(
            AnimalField::parse("nick"),
            Some(AnimalField::Nick)
        ));
    }

    #[test]
    fn resolve_emits_method() {
        assert!(GROWL_OBJECT_PET.contains("rename(times: int = 1) -> Pet"));
        assert!(matches!(PetField::parse("rename"), Some(PetField::Rename)));
        assert!(PetField::parse("missing").is_none());
    }
}
