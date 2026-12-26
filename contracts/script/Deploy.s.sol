// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import {Script, console2} from "forge-std/Script.sol";
import {AgentSpendVault} from "../src/AgentSpendVault.sol";

contract Deploy is Script {
    error UnsupportedChain(uint256 chainId);

    /// Reads VAULT_OWNER, VAULT_AGENT, PER_TX_LIMIT_WEI and DAILY_LIMIT_WEI.
    /// The signer comes from the forge command line, never from the environment.
    function run() external returns (AgentSpendVault vault) {
        if (block.chainid != 97 && block.chainid != 31337) revert UnsupportedChain(block.chainid);

        address owner = vm.envAddress("VAULT_OWNER");
        address agent = vm.envAddress("VAULT_AGENT");
        uint256 perTx = vm.envUint("PER_TX_LIMIT_WEI");
        uint256 daily = vm.envUint("DAILY_LIMIT_WEI");

        vm.startBroadcast();
        vault = new AgentSpendVault(owner, agent, perTx, daily);
        vm.stopBroadcast();

        console2.log("AgentSpendVault", address(vault));
    }
}
