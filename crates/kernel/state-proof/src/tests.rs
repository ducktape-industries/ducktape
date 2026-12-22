use abi::{ProgramRoot, Root};

use super::*;

#[test]
fn opening_a_program_the_tree_lacks_answers_none() {
    let programs = [ProgramRoot {
        program: "$network".into(),
        root: Root([1; 32]),
        size: 1,
    }];
    assert!(roots::open(&programs, &["$network", "chat"]).is_none());
    let (opened, proof) = roots::open(&programs, &["$network", "$network"]).unwrap();
    assert!(roots::holds(&roots::root(&programs).0, &opened, &proof));
}

#[test]
fn the_settled_root_is_the_one_every_node_and_linked_network_computes() {
    let programs = [("chat", 1, 5), ("files", 2, 70_000), ("forge", 3, 3)];
    let programs = programs.map(|(program, root, size)| ProgramRoot {
        program: program.into(),
        root: Root([root; 32]),
        size,
    });
    assert_eq!(
        roots::root(&programs)
            .0
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>(),
        "96322d4a79e8c0bb01e18b644d4ab13566ff256c015d1544a4ee31535c64d061"
    );
}
